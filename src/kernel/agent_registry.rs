//! Runtime registry of everything the agent planner may call: tool
//! manifests, skill packages, and the router config, loaded from
//! `/etc/agentic/{tools/<name>.json, skills/<name>/SKILL.md, router.json}`
//! (seeded at boot by `agentic_seed`, overlaid by operator edits), plus the
//! BM25 index built over them. Spec:
//! docs/superpowers/specs/2026-10-11-agent-router-skills-design.md §4–§5, §8.
//!
//! No-hardcoding rule: this module replaces the compiled-in tool and alias
//! tables, the runtime custom-tool side table, and the starter-skill
//! literal with ONE store whose every row is parsed from a
//! data file by `agent_manifest`. Built-in and operator-added tools are the
//! same kind of record; nothing the planner can see or call lives in Rust
//! source any more.
//!
//! Fail loudly: a load is all-or-nothing. A malformed manifest, a name
//! collision, or an unreadable file rejects the whole load with a specific
//! reason (and `last_load_error()` names the file), leaving the previous
//! registry — at boot, none — in place. A silently half-loaded catalog would
//! let the planner run with tools quietly missing; an empty registry makes
//! every plan fail with a visible reason instead. Every write wrapper is
//! also the repair path: when no registry is loaded it persists the
//! validated file and retries the full load, so `agent tool|skill add|rm`
//! can fix the file that broke boot without a reflash.
//!
//! Layout: the pure part (`Registry` and its methods, `Registry::
//! from_entries`) needs no filesystem and is host-tested directly; all FS
//! I/O lives in the global wrappers (`load_from_fs`, `upsert_*`,
//! `remove_*`, `set_config`) and goes through `crate::kernel::fs`.
//!
//! Locking: one `spin::Mutex` around the whole store. Callers get OWNED
//! copies (`find_tool` clones) so the lock is never held across CLI or
//! engine code; `with` runs its closure under the lock and that closure
//! must not call back into this module (the mutex is not reentrant). The
//! write wrappers DO hold it across their `fs` calls, deliberately: check,
//! persist and commit then happen as one step, so no reader can observe a
//! file on disk that the in-memory catalog disagrees with. That is safe
//! because `fs` never calls back into this module and every user of the
//! registry runs on the console thread (the SMP secondaries only ever run
//! the `llm_workers` mailbox).
//!
//! Audit: every write wrapper that changes a file emits one
//! `CONFIG_CHANGE/SUCCESS` row (see `audit` below) once the change is on
//! disk — including the repair path, whose file is persisted even when the
//! follow-up reload fails.

// UCF change-management: what the planner may call is configuration (SOC 2 CC8.1, ISO 27001 A.8.32).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use super::agent_manifest::{
    ident_eq_loose as loose, parse_router_config, parse_skill, parse_tool, tool_to_json,
    valid_alias, valid_name, Inject, ManifestError, RouterConfig, SkillOrigin, SkillPackage,
    ToolManifest, ROUTER_CONFIG_MAX_BYTES, SKILL_PACKAGE_MAX_BYTES, TOOL_MANIFEST_MAX_BYTES,
    TOOL_MANIFEST_MAX_COUNT,
};
use super::agent_policy::{Policy, Refusal};
use super::agent_router::{build_index, Index, RouteSet};
use super::package_file::{AgentSpec, NamedPlaybook, Package, PackageError, Play};

/// On-device root of the agentic data tree (spec §4.1).
pub const ROOT: &str = "/etc/agentic";

/// `tools/<name>.json`: with names capped at `NAME_MAX_LEN` (24) the file
/// name stays inside EFS2's 32-byte path-component limit.
const TOOL_SUFFIX: &str = ".json";
const SKILL_FILE: &str = "SKILL.md";
const ROUTER_FILE: &str = "router.json";
/// Directory-listing capacity: up to `TOOL_MANIFEST_MAX_COUNT` manifests
/// plus generous headroom for legacy files (pre-registry `<name>.tool`
/// records, first-design `.seed-sha` sidecars). A listing that fills this
/// buffer is reported as an error rather than silently truncated (the FS's
/// `list_dir` stops at the buffer end).
const LIST_MAX_ENTRIES: usize = TOOL_MANIFEST_MAX_COUNT * 2 + 64;

pub struct Registry {
    /// Sorted by name: the catalog renders in this order, so it must not
    /// depend on directory-listing order (the stable plan prompt is
    /// KV-cache-warmed byte-for-byte across boots).
    pub tools: Vec<ToolManifest>,
    /// Sorted by name, for the same reason.
    pub skills: Vec<SkillPackage>,
    pub config: RouterConfig,
    /// BM25 index over `tools`/`skills`; `RouteSet` ids index those Vecs,
    /// so it is rebuilt after every mutation.
    pub index: Option<Index>,
    /// Bumped on every mutation. The planner's grammar-mask cache
    /// (`llm_engine`) compares it to rebuild exactly when the catalog
    /// changed.
    pub generation: u64,
    /// Installed workflows left out at load because their name is now taken
    /// (a newer seed added a tool or skill of that name).  Skipping costs the
    /// one workflow; failing the load would cost the whole catalog (final
    /// review 2026-12-06).  Listed by `agent workflow list`, removable with
    /// `agent workflow remove`.
    pub skipped_workflows: Vec<String>,
    /// Installed agent packages (`nxpackage/1`), sorted by name.  A
    /// package's tools and skills live in `tools` / `skills` like any
    /// other; this record is what says who owns them.
    pub packages: Vec<InstalledPackage>,
    /// Stored packages left out at load (no longer valid against this
    /// image's catalog).  Listed by `agent package list`, removable.
    pub skipped_packages: Vec<String>,
    /// The skipped packages whose stored manifest is a SIGNED one: the
    /// signed-only rules (replace, remove) hold for them although nothing of
    /// theirs is loaded (security review 2026-12-06).
    pub skipped_signed: Vec<String>,
    /// The agent an operator selected with `agent use` — RAM only, gone at
    /// reboot (owner decision 2026-12-06).
    pub active: Option<ActiveAgent>,
    /// Playbooks the model drafted from an operator's instruction and a
    /// person saved (`agent playbook save`, 2026-12-17), sorted by name.
    /// The DEFAULT agent follows them; a packaged agent never does.
    pub local_playbooks: Vec<NamedPlaybook>,
    /// Stored local playbooks that no longer fit (a play's item is gone).
    pub skipped_playbooks: Vec<String>,
    /// Messages on the packages' agent channels (2026-12-17), RAM only.
    pub bus: super::agent_channel::Bus,
}

/// One installed package.  `signed` = its manifest carried a valid
/// signature of the device's config-signing key when it was installed.
#[derive(Clone, Debug, PartialEq)]
pub struct InstalledPackage {
    pub pkg: Package,
    pub signed: bool,
}

/// The selected agent with its policy and prompt resolved.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveAgent {
    pub package: String,
    pub spec: AgentSpec,
    pub policy: Option<Policy>,
    pub prompt: Option<String>,
    /// Inline plays, then each named playbook's (resolved at `agent use`).
    pub plays: Vec<Play>,
}

/// A failed load: a static reason for the boot line plus the offending
/// file and parser detail for `last_load_error()`.
#[derive(Debug)]
pub struct LoadError {
    pub reason: &'static str,
    pub detail: String,
}

impl LoadError {
    fn new(reason: &'static str, detail: String) -> Self {
        Self { reason, detail }
    }
}

/// Refusal of a single-item verb aimed at something a package installed.
const PACKAGE_OWNED: &str = "installed by a package: use agent package install|remove";

/// Does a step that calls `t` (with or without an argument) fit the tool?
fn step_fits(t: &ToolManifest, has_arg: bool) -> Result<(), &'static str> {
    if !t.plan_step || t.cli_template.split_ascii_whitespace().next() == Some("dag") {
        return Err("a step names a tool that cannot be a workflow step");
    }
    if t.takes_arg() != has_arg {
        return Err(if has_arg {
            "a step gives an argument to a tool that takes none"
        } else {
            "a step calls a tool without the argument it needs"
        });
    }
    Ok(())
}

impl Registry {
    pub fn new(config: RouterConfig) -> Self {
        let index = Some(build_index(&[], &[], &config));
        Self {
            tools: Vec::new(),
            skills: Vec::new(),
            config,
            index,
            generation: 0,
            skipped_workflows: Vec::new(),
            packages: Vec::new(),
            skipped_packages: Vec::new(),
            skipped_signed: Vec::new(),
            active: None,
            local_playbooks: Vec::new(),
            skipped_playbooks: Vec::new(),
            bus: super::agent_channel::Bus::new(),
        }
    }

    /// Exact tool name first, then aliases. The collision rule keeps every
    /// identifier unique, so at most one tool can match either way.
    pub fn find(&self, name: &str) -> Option<&ToolManifest> {
        self.tools.iter().find(|t| t.name == name).or_else(|| {
            self.tools
                .iter()
                .find(|t| t.aliases.iter().any(|a| a == name))
        })
    }

    fn skill(&self, name: &str) -> Option<&SkillPackage> {
        self.skills.iter().find(|s| s.name == name)
    }

    /// Validation `insert_tool` applies: a well-formed name, no identifier
    /// (name or alias) shared with ANOTHER tool's name/alias or with any
    /// skill name, and the manifest cap. Replacing a tool by its own name is
    /// not a collision with itself.
    fn check_tool(&self, t: &ToolManifest) -> Result<(), &'static str> {
        if !valid_name(&t.name) || !t.aliases.iter().all(|a| valid_alias(a)) {
            return Err("bad name");
        }
        let idents: Vec<&str> = core::iter::once(t.name.as_str())
            .chain(t.aliases.iter().map(String::as_str))
            .collect();
        for (i, id) in idents.iter().enumerate() {
            // An alias repeating the tool's own name or another alias would
            // make `find` ambiguous about nothing, but it is still a typo
            // the author should see.
            //
            // Compared `_`/`-`-folded (2026-10-11): the planner's lenient
            // head repair (`agent_plan::canonical_step_cmd`, board evidence
            // `rag_lookup` for the skill `rag-lookup`) maps a folded
            // spelling onto THE identifier it names, which is only
            // unambiguous while no two identifiers fold to the same text.
            if idents[..i].iter().any(|x| loose(x, id)) {
                return Err("name collision");
            }
            if self.skills.iter().any(|s| loose(&s.name, id)) {
                return Err("name collision");
            }
            let taken = self
                .tools
                .iter()
                .filter(|u| u.name != t.name)
                .any(|u| loose(&u.name, id) || u.aliases.iter().any(|a| loose(a, id)));
            if taken {
                return Err("name collision");
            }
        }
        let replacing = self.tools.iter().any(|u| u.name == t.name);
        if !replacing && self.tools.len() >= TOOL_MANIFEST_MAX_COUNT {
            return Err("too many tools");
        }
        Ok(())
    }

    fn check_skill(&self, s: &SkillPackage) -> Result<(), &'static str> {
        if !valid_name(&s.name) {
            return Err("bad name");
        }
        // `_`/`-`-folded, as in `check_tool` (why: see there) — which also
        // makes another skill a clash (`a_b` vs `a-b`), not just a tool.
        let taken = self
            .tools
            .iter()
            .any(|t| loose(&t.name, &s.name) || t.aliases.iter().any(|a| loose(a, &s.name)))
            || self
                .skills
                .iter()
                .any(|o| o.name != s.name && loose(&o.name, &s.name));
        if taken {
            return Err("name collision");
        }
        Ok(())
    }

    // ── installed workflow files (2026-12-06, spec
    // docs/superpowers/specs/2026-12-06-workflow-file-design.md §8) ──────
    // A deployed `nxworkflow/1` file is a skill tagged `origin: workflow`.
    // These are the pure install rules; the locked/persisting wrappers are
    // `install_workflow` / `remove_workflow` below.

    /// May `w` be installed?  `Ok(true)` = it replaces an installed
    /// workflow of the same name (an upgrade), `Ok(false)` = new.
    /// A workflow never gains authority: every step must name a tool that
    /// is ALREADY registered, by its canonical name (an alias is a model
    /// convenience, not something a deployed file may depend on).  Its name
    /// may replace only another installed workflow — never a seed or
    /// console skill, a tool or an alias (`_`/`-`-folded, as everywhere).
    pub fn workflow_install_check(
        &self,
        w: &super::workflow_file::WorkflowFile,
    ) -> Result<bool, &'static str> {
        // The same questions the run-time render asks of each step
        // (`cli.rs console_plan_step_rendered_command`), asked at install so
        // a file never installs and then can only fail: the tool exists,
        // may be a plan step, takes an argument exactly when the step gives
        // one, and does not re-enter the `dag` executor.
        for s in &w.steps {
            let mut words = s.cmd.split_ascii_whitespace();
            let tool = words.next().unwrap_or("");
            let Some(t) = self.tools.iter().find(|t| t.name == tool) else {
                return Err("unknown tool");
            };
            step_fits(t, words.next().is_some())?;
        }
        if self.skill_owner(&w.name).is_some() {
            return Err(PACKAGE_OWNED);
        }
        if let Some(existing) = self.skill(&w.name) {
            return if existing.origin == SkillOrigin::Workflow {
                Ok(true)
            } else {
                Err("name taken")
            };
        }
        let taken = self
            .tools
            .iter()
            .any(|t| loose(&t.name, &w.name) || t.aliases.iter().any(|a| loose(a, &w.name)))
            || self.skills.iter().any(|o| loose(&o.name, &w.name));
        if taken {
            return Err("name taken");
        }
        Ok(false)
    }

    /// The first installed workflow with a step that calls `tool`.  Used to
    /// refuse `agent tool rm` of a tool a deployed workflow depends on
    /// (seed skills are not pinned this way: the seed is the kernel team's
    /// to keep consistent, a deployed file is somebody else's).
    pub fn tool_used_by_workflow(&self, tool: &str) -> Option<&str> {
        self.skills
            .iter()
            .filter(|s| s.origin == SkillOrigin::Workflow)
            .find(|s| {
                super::taskgraph::parse_manifest(s.dag_json.as_bytes()).is_ok_and(|m| {
                    m.steps
                        .iter()
                        .any(|st| st.cmd.split_ascii_whitespace().next() == Some(tool))
                })
            })
            .map(|s| s.name.as_str())
    }

    pub fn workflow_count(&self) -> usize {
        self.skills
            .iter()
            .filter(|s| s.origin == SkillOrigin::Workflow)
            .count()
    }

    // ── agent packages (2026-12-06, spec
    // docs/superpowers/specs/2026-12-06-agent-package-design.md) ─────────

    pub fn package(&self, name: &str) -> Option<&InstalledPackage> {
        self.packages.iter().find(|p| p.pkg.name == name)
    }

    /// The package that installed tool `name`, if one did.
    pub fn tool_owner(&self, name: &str) -> Option<&str> {
        self.packages
            .iter()
            .find(|p| p.pkg.tools.iter().any(|t| t.name == name))
            .map(|p| p.pkg.name.as_str())
    }

    /// The package that installed skill or workflow `name`, if one did.
    pub fn skill_owner(&self, name: &str) -> Option<&str> {
        self.packages
            .iter()
            .find(|p| p.pkg.skills.iter().any(|s| s.name == name))
            .map(|p| p.pkg.name.as_str())
    }

    /// May `pkg` be installed (or replace the installed package of the same
    /// name)?  Nothing is changed.  The rules are the single-file rules
    /// applied to the whole package at once: no name of the catalog is
    /// taken or replaced, every step fits its tool, every name the package
    /// leaves open exists on this device, and an upgrade does not take away
    /// a tool something else still uses.
    pub fn package_install_check(&self, pkg: &Package) -> Result<(), &'static str> {
        let old = self.package(&pkg.name).map(|p| &p.pkg);
        let old_tool = |n: &str| old.is_some_and(|o| o.tools.iter().any(|t| t.name == n));
        let old_skill = |n: &str| old.is_some_and(|o| o.skills.iter().any(|s| s.name == n));
        // The catalog as it will be once the old version is taken out.
        let kept_tools = || self.tools.iter().filter(|t| !old_tool(&t.name));
        let kept_skills = || self.skills.iter().filter(|s| !old_skill(&s.name));
        let taken = |id: &str| {
            kept_tools().any(|t| loose(&t.name, id) || t.aliases.iter().any(|a| loose(a, id)))
                || kept_skills().any(|s| loose(&s.name, id))
        };
        for t in &pkg.tools {
            if !t.aliases.iter().all(|a| valid_alias(a)) {
                return Err("bad tool alias");
            }
            if core::iter::once(&t.name)
                .chain(t.aliases.iter())
                .any(|id| taken(id))
            {
                return Err("name taken");
            }
        }
        if kept_tools().count() + pkg.tools.len() > TOOL_MANIFEST_MAX_COUNT {
            return Err("too many tools");
        }
        if pkg.skills.iter().any(|s| taken(&s.name)) {
            return Err("name taken");
        }
        let tool = |n: &str| {
            pkg.tools
                .iter()
                .find(|t| t.name == n)
                .or_else(|| kept_tools().find(|t| t.name == n))
        };
        for w in &pkg.skills {
            for st in &w.steps {
                let mut words = st.cmd.split_ascii_whitespace();
                let Some(t) = tool(words.next().unwrap_or("")) else {
                    return Err("unknown tool");
                };
                step_fits(t, words.next().is_some())?;
            }
        }
        for (name, is_skill) in pkg.external_refs() {
            let found = if is_skill {
                kept_skills().any(|s| s.name == name)
            } else {
                kept_tools().any(|t| t.name == name)
            };
            if !found {
                return Err(if is_skill {
                    "unknown skill"
                } else {
                    "unknown tool"
                });
            }
        }
        // Agents and channels (2026-12-17).  Agent and channel names are
        // device-wide: a channel's permission names one agent, so a second
        // package may not bring an agent of the same name.  An agent a
        // channel names from elsewhere must be installed now.
        let others = || self.packages.iter().filter(|p| p.pkg.name != pkg.name);
        if pkg
            .agents
            .iter()
            .any(|a| others().any(|o| o.pkg.agents.iter().any(|b| b.name == a.name)))
        {
            return Err("agent name taken");
        }
        if pkg
            .channels
            .iter()
            .any(|c| others().any(|o| o.pkg.channel_named(&c.name).is_some()))
        {
            return Err("channel name taken");
        }
        for n in pkg.external_agents() {
            if !others().any(|o| o.pkg.agents.iter().any(|a| a.name == n)) {
                return Err("a channel names an agent that is not installed");
            }
        }
        // An upgrade may not drop an agent another package's channel names.
        if let Some(o) = old {
            for a in &o.agents {
                if !pkg.agents.iter().any(|n| n.name == a.name)
                    && others().any(|u| u.pkg.channel_names_agent(&a.name))
                {
                    return Err("an agent this version removes is named by a channel");
                }
            }
        }
        // Playbook libraries (2026-12-17).  Names are device-wide: one
        // installed package provides each.  The catalog the playbooks are
        // checked against is the one this package leaves.
        let other = |n: &str| {
            self.packages
                .iter()
                .filter(|p| p.pkg.name != pkg.name)
                .find_map(|p| p.pkg.playbook_named(n))
        };
        if pkg.playbooks.iter().any(|b| {
            other(&b.name).is_some() || self.local_playbooks.iter().any(|l| l.name == b.name)
        }) {
            return Err("playbook name taken");
        }
        for a in &pkg.agents {
            super::package_file::resolve_plays(a, |n| pkg.playbook_named(n).or_else(|| other(n)))?;
        }
        // Another package's agent that follows a playbook of this package
        // must still be able to run every play of the new version.
        for user in self.packages.iter().filter(|p| p.pkg.name != pkg.name) {
            for a in &user.pkg.agents {
                if !a
                    .playbooks
                    .iter()
                    .any(|n| old.is_some_and(|o| o.playbook_named(n).is_some()))
                {
                    continue;
                }
                let found = |n: &str| {
                    user.pkg
                        .playbook_named(n)
                        .or_else(|| pkg.playbook_named(n))
                        .or_else(|| other(n))
                };
                if super::package_file::resolve_plays(a, found).is_err() {
                    return Err("a playbook this version changes or removes is still used");
                }
            }
        }
        if let Some(o) = old {
            let dropped = o
                .tools
                .iter()
                .filter(|t| !pkg.tools.iter().any(|n| n.name == t.name));
            for t in dropped {
                if self.tool_used_outside(&t.name, &o.name)
                    || self.package_naming(&t.name, false, Some(&o.name)).is_some()
                {
                    return Err("a tool this version removes is still used");
                }
            }
            if o.skills.iter().any(|k| {
                !pkg.skills.iter().any(|n| n.name == k.name)
                    && self.package_naming(&k.name, true, Some(&o.name)).is_some()
            }) {
                return Err("a skill this version removes is still used");
            }
        }
        Ok(())
    }

    /// The package (other than `except`) that names tool or skill `name` in
    /// a step, a policy or an agent without owning it.  Taking that item
    /// away would get the whole package skipped at the next boot (final
    /// review 2026-12-06: a Staged-tier `agent tool rm` could knock out a
    /// signed package and its policy that way).
    pub fn package_naming(&self, name: &str, is_skill: bool, except: Option<&str>) -> Option<&str> {
        self.packages
            .iter()
            .filter(|p| Some(p.pkg.name.as_str()) != except)
            .find(|p| p.pkg.external_refs().contains(&(name, is_skill)))
            .map(|p| p.pkg.name.as_str())
    }

    /// Is tool `tool` called by a skill that package `owner` does not own?
    fn tool_used_outside(&self, tool: &str, owner: &str) -> bool {
        self.skills
            .iter()
            .filter(|s| self.skill_owner(&s.name) != Some(owner))
            .any(|s| {
                super::taskgraph::parse_manifest(s.dag_json.as_bytes()).is_ok_and(|m| {
                    m.steps
                        .iter()
                        .any(|st| st.cmd.split_ascii_whitespace().next() == Some(tool))
                })
            })
    }

    /// Take a package's tools and skills out of the catalog (no rebuild).
    fn drop_package_items(&mut self, name: &str) {
        let Some(i) = self.packages.iter().position(|p| p.pkg.name == name) else {
            return;
        };
        let old = self.packages.remove(i);
        self.tools
            .retain(|t| !old.pkg.tools.iter().any(|o| o.name == t.name));
        self.skills
            .retain(|s| !old.pkg.skills.iter().any(|o| o.name == s.name));
        if self.active.as_ref().is_some_and(|a| a.package == name) {
            self.active = None;
        }
        self.retain_channels();
    }

    /// Forget the messages of every channel no installed package declares.
    fn retain_channels(&mut self) {
        let keep: Vec<String> = self
            .packages
            .iter()
            .flat_map(|p| p.pkg.channels.iter().map(|c| c.name.clone()))
            .collect();
        let keep: Vec<&str> = keep.iter().map(String::as_str).collect();
        self.bus.retain(&keep);
    }

    /// The declared channel `name` and its package.
    pub fn channel(
        &self,
        name: &str,
    ) -> Option<(&InstalledPackage, &super::package_file::ChannelSpec)> {
        self.packages
            .iter()
            .find_map(|p| p.pkg.channel_named(name).map(|c| (p, c)))
    }

    /// The agent that speaks now: the selected one, else `default`.
    pub fn speaker(&self) -> String {
        self.active.as_ref().map_or_else(
            || String::from(super::package_file::DEFAULT_AGENT),
            |a| a.spec.name.clone(),
        )
    }

    /// Put a CHECKED package into the catalog, replacing an installed one
    /// of the same name (no rebuild).
    fn apply_package(&mut self, pkg: Package, signed: bool) -> Result<(), &'static str> {
        let mut skills = Vec::new();
        for w in &pkg.skills {
            skills.push(
                parse_skill(&w.name, &w.to_skill_markdown())
                    .map_err(|_| "rendered skill did not validate")?,
            );
        }
        self.drop_package_items(&pkg.name);
        for t in &pkg.tools {
            self.put_tool(t.clone());
        }
        for s in skills {
            self.put_skill(s);
        }
        let at = self
            .packages
            .binary_search_by(|p| p.pkg.name.as_str().cmp(&pkg.name))
            .unwrap_or_else(|i| i);
        self.packages.insert(at, InstalledPackage { pkg, signed });
        Ok(())
    }

    /// Every play of the local playbooks, in name order (the default
    /// agent's playbook).
    pub fn local_plays(&self) -> Vec<Play> {
        self.local_playbooks
            .iter()
            .flat_map(|b| b.plays.iter().cloned())
            .collect()
    }

    /// May local playbook `b` be saved (replacing one of the same name)?
    /// Every `do` must be a tool or skill of this device, the name must not
    /// be a package's playbook, and the default agent's plays stay at most
    /// [`super::package_file::MAX_AGENT_PLAYS`].
    pub fn local_playbook_check(&self, b: &NamedPlaybook) -> Result<(), &'static str> {
        if self
            .packages
            .iter()
            .any(|p| p.pkg.playbook_named(&b.name).is_some())
        {
            return Err("playbook name taken by a package");
        }
        for pl in &b.plays {
            if self.find(&pl.run).is_none() && !self.skills.iter().any(|s| s.name == pl.run) {
                return Err("a play names a tool or skill this device does not have");
            }
        }
        let others: usize = self
            .local_playbooks
            .iter()
            .filter(|o| o.name != b.name)
            .map(|o| o.plays.len())
            .sum();
        if others + b.plays.len() > super::package_file::MAX_AGENT_PLAYS {
            return Err("the local playbooks would hold more than 16 plays");
        }
        Ok(())
    }

    /// Playbook `name` for an agent of package `own`: that package's own
    /// first, else the installed library that provides it.
    pub fn find_playbook(&self, own: &str, name: &str) -> Option<&NamedPlaybook> {
        self.package(own)
            .and_then(|p| p.pkg.playbook_named(name))
            .or_else(|| {
                self.packages
                    .iter()
                    .find_map(|p| p.pkg.playbook_named(name))
            })
    }

    /// Every play agent `a` of package `own` follows
    /// (`package_file::resolve_plays`).
    pub fn agent_plays(&self, own: &str, a: &AgentSpec) -> Result<Vec<Play>, &'static str> {
        super::package_file::resolve_plays(a, |n| self.find_playbook(own, n))
    }

    /// The installed package (other than `except`) with an agent that
    /// names playbook `name` from outside its own package.
    pub fn package_using_playbook(&self, name: &str, except: &str) -> Option<&str> {
        self.packages
            .iter()
            .filter(|p| p.pkg.name != except)
            .find(|p| p.pkg.external_playbooks().contains(&name))
            .map(|p| p.pkg.name.as_str())
    }

    /// The agent `name` of any installed package.
    pub fn agent(&self, name: &str) -> Option<(&InstalledPackage, &AgentSpec)> {
        self.packages
            .iter()
            .find_map(|p| p.pkg.agents.iter().find(|a| a.name == name).map(|a| (p, a)))
    }

    /// Would `tool` be refused right now?  Consulted for every tool call
    /// (`cli.rs map_tool_name_to_command`).  In force, each on its own and
    /// all at once: the selected agent's tool list, the selected agent's
    /// policy, and `run_policy` — the policy of the package whose skill is
    /// running.  `approved(tool)` is asked only when everything else
    /// passes, so an approval is spent only on a call that then runs.
    pub fn policy_decide(
        &self,
        tool: &ToolManifest,
        run_policy: Option<&Policy>,
        approved: &mut dyn FnMut(&str) -> bool,
    ) -> Result<(), (String, Refusal)> {
        let mut policies: Vec<&Policy> = Vec::new();
        if let Some(a) = &self.active {
            if !a.spec.tools.iter().any(|n| n == &tool.name) {
                return Err((format!("agent {}", a.spec.name), Refusal::NotAllowed));
            }
            policies.extend(a.policy.as_ref());
        }
        policies.extend(run_policy);
        for p in &policies {
            if let Err(r) = p.decide(tool, true) {
                return Err((p.name.clone(), r));
            }
        }
        if let Some(p) = policies.iter().find(|p| p.needs_approval(&tool.name)) {
            if !approved(&tool.name) {
                return Err((p.name.clone(), Refusal::NeedsApproval));
            }
        }
        Ok(())
    }

    /// Replace by name or insert at the sorted position; no index rebuild.
    fn put_tool(&mut self, t: ToolManifest) {
        match self
            .tools
            .binary_search_by(|u| u.name.as_str().cmp(&t.name))
        {
            Ok(i) => self.tools[i] = t,
            Err(i) => self.tools.insert(i, t),
        }
    }

    fn put_skill(&mut self, s: SkillPackage) {
        match self
            .skills
            .binary_search_by(|u| u.name.as_str().cmp(&s.name))
        {
            Ok(i) => self.skills[i] = s,
            Err(i) => self.skills.insert(i, s),
        }
    }

    /// Insert or replace (same name) a tool, then rebuild the index.
    pub fn insert_tool(&mut self, t: ToolManifest) -> Result<(), &'static str> {
        self.check_tool(&t)?;
        self.put_tool(t);
        self.rebuild_index();
        Ok(())
    }

    /// Insert or replace (same name) a skill, then rebuild the index.
    pub fn insert_skill(&mut self, s: SkillPackage) -> Result<(), &'static str> {
        self.check_skill(&s)?;
        self.put_skill(s);
        self.rebuild_index();
        Ok(())
    }

    /// Remove a tool by its canonical name (aliases are not accepted: a
    /// removal names exactly the file it deletes).
    pub fn remove_tool(&mut self, name: &str) -> Result<(), &'static str> {
        let i = self
            .tools
            .iter()
            .position(|t| t.name == name)
            .ok_or("not found")?;
        self.tools.remove(i);
        self.rebuild_index();
        Ok(())
    }

    pub fn remove_skill(&mut self, name: &str) -> Result<(), &'static str> {
        let i = self
            .skills
            .iter()
            .position(|s| s.name == name)
            .ok_or("not found")?;
        self.skills.remove(i);
        self.rebuild_index();
        Ok(())
    }

    pub fn set_config(&mut self, config: RouterConfig) {
        self.config = config;
        self.rebuild_index();
    }

    pub fn rebuild_index(&mut self) {
        self.index = Some(build_index(&self.tools, &self.skills, &self.config));
        self.generation = self.generation.wrapping_add(1);
    }

    /// Builds a registry from `(path, bytes)` entries whose paths are
    /// relative to the data root — the same shape `agentic_seed::entries`
    /// yields, so the compiled-in seed itself loads through here in tests.
    /// `router.json` is required; `tools/<name>.json` and
    /// `skills/<name>/SKILL.md` are parsed; every other path (prompt
    /// templates, the `.seed-shas` marker file, legacy `<name>.tool`
    /// records) is not registry data and is skipped. A tool file must be
    /// named after the tool it holds, because `upsert_tool` addresses tools
    /// by that file name — a mismatch would let two files define one name.
    pub fn from_entries(entries: &[(&str, &[u8])]) -> Result<Registry, LoadError> {
        let utf8 = |path: &str, bytes: &[u8]| -> Result<String, LoadError> {
            core::str::from_utf8(bytes)
                .map(String::from)
                .map_err(|_| LoadError::new("file not utf-8", String::from(path)))
        };
        let &(router_path, router_bytes) = entries
            .iter()
            .find(|(p, _)| *p == ROUTER_FILE)
            .ok_or_else(|| LoadError::new("router.json missing", String::from(ROUTER_FILE)))?;
        let config = parse_router_config(&utf8(router_path, router_bytes)?)
            .map_err(|e| LoadError::new("bad router.json", format!("{router_path}: {e:?}")))?;
        let mut reg = Registry::new(config);
        for &(path, bytes) in entries {
            let Some(file) = path.strip_prefix("tools/") else {
                continue;
            };
            let Some(stem) = file.strip_suffix(TOOL_SUFFIX) else {
                continue;
            };
            let t = parse_tool(&utf8(path, bytes)?)
                .map_err(|e| LoadError::new("bad tool manifest", format!("{path}: {e:?}")))?;
            if t.name != stem {
                return Err(LoadError::new(
                    "tool file name mismatch",
                    format!("{path}: name {}", t.name),
                ));
            }
            // `check_tool` treats a same-name tool as a replacement; within
            // one load that can only be a duplicated entry.
            if reg.tools.iter().any(|u| u.name == t.name) {
                return Err(LoadError::new("name collision", String::from(path)));
            }
            reg.check_tool(&t)
                .map_err(|r| LoadError::new(r, String::from(path)))?;
            reg.put_tool(t);
        }
        for &(path, bytes) in entries {
            let Some(rest) = path.strip_prefix("skills/") else {
                continue;
            };
            let Some(dir) = rest.strip_suffix("/SKILL.md") else {
                continue;
            };
            let s = parse_skill(dir, &utf8(path, bytes)?)
                .map_err(|e| LoadError::new("bad skill package", format!("{path}: {e:?}")))?;
            if reg.skill(&s.name).is_some() {
                return Err(LoadError::new("name collision", String::from(path)));
            }
            if let Err(r) = reg.check_skill(&s) {
                // An operator-installed third-party file never blocks the
                // device's own catalog; a seed or hand-written skill still
                // fails the load as before.
                if s.origin == SkillOrigin::Workflow {
                    reg.skipped_workflows.push(s.name);
                    continue;
                }
                return Err(LoadError::new(r, String::from(path)));
            }
            reg.put_skill(s);
        }
        // Packages last, against the finished catalog.  A stored package
        // that no longer fits this image (a name now taken, a tool gone)
        // is left out and listed — it never costs the device its catalog.
        // Several passes (2026-12-17): a package whose agent follows a
        // playbook library loads once the library has, whatever the file
        // order.  Each pass loads at least one package or ends.
        let mut pending: Vec<(bool, &str, Option<Package>)> = Vec::new();
        for &(path, bytes) in entries {
            let (signed, file) = if let Some(f) = path.strip_prefix(PKG_SIGNED_DIR) {
                (true, f)
            } else if let Some(f) = path.strip_prefix(PKG_UNSIGNED_DIR) {
                (false, f)
            } else {
                continue;
            };
            let Some(stem) = file.strip_suffix(".json") else {
                continue;
            };
            let parsed = core::str::from_utf8(bytes)
                .ok()
                .and_then(|t| super::package_file::parse(t).ok())
                .filter(|p| p.name == stem && (signed || !p.needs_signature()));
            pending.push((signed, stem, parsed));
        }
        loop {
            let before = pending.len();
            let mut i = 0;
            while i < pending.len() {
                let fits = pending[i].2.as_ref().is_some_and(|p| {
                    reg.package(&p.name).is_none() && reg.package_install_check(p).is_ok()
                });
                if fits {
                    let (signed, stem, p) = pending.remove(i);
                    if let Some(p) = p {
                        if reg.apply_package(p, signed).is_err() {
                            pending.push((signed, stem, None));
                        }
                    }
                } else {
                    i += 1;
                }
            }
            if pending.len() == before {
                break;
            }
        }
        for (signed, stem, _) in pending {
            reg.skipped_packages.push(String::from(stem));
            if signed {
                reg.skipped_signed.push(String::from(stem));
            }
        }
        // Local playbooks last, against the finished catalog; one that no
        // longer fits is left out and listed, never fatal.
        for &(path, bytes) in entries {
            let Some(stem) = path
                .strip_prefix(PLAYBOOK_DIR)
                .and_then(|f| f.strip_suffix(".json"))
            else {
                continue;
            };
            let parsed = core::str::from_utf8(bytes)
                .ok()
                .and_then(|t| super::package_file::parse_local_playbook(t).ok())
                .filter(|b| b.name == stem && reg.local_playbook_check(b).is_ok());
            match parsed {
                Some(b) => {
                    let at = reg
                        .local_playbooks
                        .binary_search_by(|o| o.name.as_str().cmp(&b.name))
                        .unwrap_or_else(|i| i);
                    reg.local_playbooks.insert(at, b);
                }
                None => reg.skipped_playbooks.push(String::from(stem)),
            }
        }
        reg.rebuild_index();
        Ok(reg)
    }
}

/// Where installed package manifests are stored under the data root.  The
/// directory says whether the manifest was signature-checked at install.
const PKG_SIGNED_DIR: &str = "packages/signed/";
/// Local playbooks (2026-12-17), kernel-written only
/// (`fs_write_policy::KERNEL_ONLY_WRITE_DIRS`).
const PLAYBOOK_DIR: &str = "playbooks/";
const PKG_UNSIGNED_DIR: &str = "packages/unsigned/";

fn package_rel(name: &str, signed: bool) -> String {
    format!(
        "{}{name}.json",
        if signed {
            PKG_SIGNED_DIR
        } else {
            PKG_UNSIGNED_DIR
        }
    )
}

static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);
static LAST_LOAD_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// Runs `f` on the loaded registry (None when nothing is loaded). The lock
/// is held for the duration of `f`: never call another function of this
/// module from inside it.
pub fn with<R>(f: impl FnOnce(&Registry) -> R) -> Option<R> {
    REGISTRY.lock().as_ref().map(f)
}

/// Current mutation generation; 0 while no registry is loaded.
pub fn generation() -> u64 {
    with(|r| r.generation).unwrap_or(0)
}

/// `"<file>: <parser detail>"` of the most recent failed load, if any.
pub fn last_load_error() -> Option<String> {
    LAST_LOAD_ERROR.lock().clone()
}

/// Owned copy, so callers never hold the registry lock while rendering or
/// executing the tool.
pub fn find_tool(name: &str) -> Option<ToolManifest> {
    with(|r| r.find(name).cloned()).flatten()
}

/// Tool names in catalog order; `plan_step_only` drops tools a plan step
/// may not invoke (`plan_step: false`, e.g. `dag_*`).
pub fn tool_names(plan_step_only: bool) -> Vec<String> {
    with(|r| {
        r.tools
            .iter()
            .filter(|t| t.plan_step || !plan_step_only)
            .map(|t| t.name.clone())
            .collect()
    })
    .unwrap_or_default()
}

pub fn skill_names() -> Vec<String> {
    with(|r| r.skills.iter().map(|s| s.name.clone()).collect()).unwrap_or_default()
}

/// Compact capability meta block for prompt context (2026-10-21, operator
/// directive): one `name - description` line per tool and skill — META
/// ONLY, never SKILL.md bodies, tool templates or examples.  Prompt
/// consumers like the synthesis gate need to know what EXISTS, not how to
/// do it; full bodies would blow the gate probe's prefill budget and
/// distract a weak extractor model.  Both vecs are name-sorted, so the
/// block is byte-stable across boots and can ride inside a KV-cached
/// prompt prefix (a registry mutation changes the bytes, which invalidates
/// the snapshot hash by design).  Hard-capped to bound cold-prefill cost.
pub fn catalog_meta() -> String {
    /// Budget for the whole meta block, bytes (≈512 tokens worst case).
    const CATALOG_META_MAX_BYTES: usize = 2048;
    with(|r| {
        let mut out = String::new();
        let mut push_line = |kind: &str, name: &str, description: &str| {
            // Manifest descriptions are authored single-line; defend the
            // prompt shape anyway — a stray newline would splice a fake
            // instruction line into the consumer's system text.
            let line = format!("{kind} {name} - {}", description.replace('\n', " "));
            if out.len() + line.len() + 1 > CATALOG_META_MAX_BYTES {
                return false;
            }
            out.push_str(&line);
            out.push('\n');
            true
        };
        for t in &r.tools {
            if !push_line("tool", &t.name, &t.description) {
                break;
            }
        }
        for s in &r.skills {
            if !push_line("skill", &s.name, &s.description) {
                break;
            }
        }
        out
    })
    .unwrap_or_default()
}

/// The skill's taskgraph manifest (the fenced `json` block of its
/// `SKILL.md`), for `agent skill run` and the planner's skill expansion.
pub fn skill_dag(name: &str) -> Option<String> {
    with(|r| r.skill(name).map(|s| s.dag_json.clone())).flatten()
}

/// Command heads of the steps of every saved skill `request` itself asks for
/// (2026-12-28): it names the skill, or a clause is settled by the skill
/// (the rule of [`direct_plan_parts`]).  A skill only the model chose is not
/// among them.
pub fn requested_skill_heads(request: &str) -> Vec<String> {
    let settled: Vec<String> = super::agent_router::split_clauses(request)
        .into_iter()
        .filter_map(direct_plan_parts)
        .flatten()
        .filter(|p| matches!(p, DirectPart::Skill { .. }))
        .map(|p| String::from(p.name()))
        .collect();
    let dags: Vec<String> = with(|r| {
        r.skills
            .iter()
            .filter(|s| {
                settled.contains(&s.name) || super::package_file::phrase_in(&s.name, request)
            })
            .map(|s| s.dag_json.clone())
            .collect()
    })
    .unwrap_or_default();
    dags.iter()
        .filter_map(|d| super::taskgraph::parse_manifest(d.as_bytes()).ok())
        .flat_map(|m| m.steps)
        .map(|s| s.cmd.split(' ').next().unwrap_or("").replace('-', "_"))
        .collect()
}

/// The skill's single REQUIRED parameter name, `None` for an unknown skill
/// or any other required-parameter count — the plan-author bare-argument
/// keying (`agent_plan::key_bare_skill_args_report`, board 2026-10-31)
/// only ever fills in a parameter when there is exactly one it could be.
pub fn skill_sole_required_param(name: &str) -> Option<String> {
    with(|r| {
        let mut req = r.skill(name)?.params.iter().filter(|p| p.required);
        match (req.next(), req.next()) {
            (Some(p), None) => Some(p.name.clone()),
            _ => None,
        }
    })
    .flatten()
}

/// Ranks `request` against the index; `k_override` replaces
/// `router.json`'s `k` (e.g. a widened retry).
pub fn route(request: &str, k_override: Option<usize>) -> Option<RouteSet> {
    with(|r| {
        let mut rs = r
            .index
            .as_ref()
            .map(|i| i.route(request, k_override.unwrap_or(r.config.k)))?;
        // A selected agent sees only its own catalog.  (The refusal that
        // enforces this is `policy_decide`; this keeps the planner from
        // being shown what it could not run.)
        if let Some(a) = &r.active {
            rs.tools.retain(|&i| {
                r.tools
                    .get(usize::from(i))
                    .is_some_and(|t| a.spec.tools.contains(&t.name))
            });
            rs.skills.retain(|&i| {
                r.skills
                    .get(usize::from(i))
                    .is_some_and(|s| a.spec.skills.contains(&s.name))
            });
            // Playbook triggers (2026-12-17): the item a matching play names
            // goes to the FRONT of the route, added when BM25 missed it, so
            // the prompt budget never drops it and the grammar mask allows
            // it.  Plays are applied last-first, which leaves them in
            // playbook order at the front.  `do` is one of the agent's own
            // names (package_file::parse_playbook), so this never widens the
            // agent's catalog.
        }
        // The default agent follows the local playbooks (2026-12-17).
        let plays = match &r.active {
            Some(a) => a.plays.clone(),
            None => r.local_plays(),
        };
        let hits: Vec<&str> = super::package_file::plays_for(&plays, request)
            .map(|p| p.run.as_str())
            .collect();
        for run in hits.iter().rev() {
            if let Some(i) = r.tools.iter().position(|t| t.name == *run) {
                pin_front(&mut rs.tools, i);
            } else if let Some(i) = r.skills.iter().position(|s| s.name == *run) {
                pin_front(&mut rs.skills, i);
            }
        }
        Some(rs)
    })
    .flatten()
}

/// Move registry index `i` to the front of a route list (added if absent).
/// Indices past `u16` cannot be in a route and are left alone.
fn pin_front(list: &mut Vec<u16>, i: usize) {
    let Ok(i) = u16::try_from(i) else {
        return;
    };
    list.retain(|&x| x != i);
    list.insert(0, i);
}

/// The tool to run for `request` without planning (`Index::sole_full_match`),
/// under the same filter as [`clause_tool_names`]: a plan-step tool that needs
/// no argument and sends nothing off the device.
pub fn direct_tool_name(request: &str) -> Option<String> {
    with(|r| {
        let i = r.index.as_ref()?.sole_full_match(request)?;
        r.tools
            .get(usize::from(i))
            .filter(|t| t.plan_step && !t.egress && !t.parameters.iter().any(|p| p.required))
            .map(|t| t.name.clone())
    })
    .flatten()
}

/// Names of the tools the router picks for the individual clauses of
/// `request` (see `Index::clause_tools`), limited to ones a plan can add
/// without inventing anything: plan-step tools that need no argument and
/// send nothing off the device.  Tier is NOT a filter: `full` marks
/// capability level, not mutation (`sshd_status` is full-tier and read-only;
/// board bench 2026-10-16 task 7), and the clause names the tool the
/// operator asked for.
/// Steps clause completion may append, as `(tool name, step cmd)` in clause
/// order (2026-11-19). An argument-free tool gives `cmd == name`, exactly
/// what [`clause_tool_names`] lists. A tool whose manifest sets `clause_arg`
/// gives `"<name> <clause>"`: its one argument is the operator's own clause,
/// under the same rule every authored argument meets (1..=128 bytes, no
/// control character, no `;`); a clause that fails the rule adds nothing.
/// The render and tier gates still judge the step like a model-written one.
pub fn clause_steps(request: &str) -> Vec<(String, String)> {
    let mut steps: Vec<(String, String)> = with(|r| {
        let Some(idx) = r.index.as_ref() else {
            return Vec::new();
        };
        idx.clause_tools_text(request)
            .into_iter()
            .filter_map(|(i, clause)| {
                let t = r.tools.get(usize::from(i))?;
                if !t.plan_step || t.egress {
                    return None;
                }
                if !t.parameters.iter().any(|p| p.required) {
                    return Some((t.name.clone(), t.name.clone()));
                }
                let clause = clause.trim();
                let arg_ok = !clause.is_empty()
                    && clause.len() <= 128
                    && clause.chars().all(|c| !c.is_control() && c != ';');
                (t.clause_arg && arg_ok)
                    .then(|| (t.name.clone(), alloc::format!("{} {clause}", t.name)))
            })
            .collect()
    })
    .unwrap_or_default();
    // Two clauses may pick one tool; only a repeated command is dropped.
    let mut seen: Vec<String> = Vec::new();
    steps.retain(|(_, cmd)| {
        let new = !seen.contains(cmd);
        if new {
            seen.push(cmd.clone());
        }
        new
    });
    steps
}

/// Step pins for a model-written plan (2026-12-18; see
/// `agent_router::Index::settled_actions` and `agent_router::
/// set_plan_step_pins`): per action clause, the name of the tool the step
/// must invoke, or `None`.  Only a plan-step tool that sends nothing off
/// the device and that the prompt LISTS (`shown`) is pinned -- the same
/// per-tool rules as [`clause_steps`], which appends exactly these tools to
/// a plan that omits them.  The argument of an argument tool stays the
/// author's.
pub fn plan_step_pins(request: &str, shown: &super::agent_router::RouteSet) -> Vec<Option<String>> {
    with(|r| {
        let Some(idx) = r.index.as_ref() else {
            return Vec::new();
        };
        let required = |t: u16| {
            r.tools
                .get(usize::from(t))
                .is_some_and(|t| t.parameters.iter().any(|p| p.required))
        };
        idx.settled_actions(request, &required)
            .into_iter()
            .map(|pin| {
                let i = pin.filter(|i| shown.tools.contains(i))?;
                let t = r.tools.get(usize::from(i))?;
                (t.plan_step && !t.egress).then(|| t.name.clone())
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Per action clause of `request`, the command head (the `cli_template`
/// text before its first `{`, trimmed) of the tool that SETTLES the clause,
/// or `None` (2026-12-18, final review I2).  Same rule as [`plan_step_pins`]
/// (`Index::settled_actions`: top candidate is a tool holding every term of
/// an argument-free clause, `min_hits` for an argument tool; a weak top pick
/// such as "delete all logs" -> a log-view tool on 1 of 3 terms stays
/// `None`) WITHOUT the prompt-listing and egress filters: an off-device tool
/// still settles its clause, the loop just never gets to run it unless the
/// author plans it.  The step-mode loop calls this to decide that a model
/// with nothing left to propose has really answered the request
/// (`loop_bench::every_action_settled`).
pub fn settled_action_heads(request: &str) -> Vec<Option<String>> {
    with(|r| {
        let Some(idx) = r.index.as_ref() else {
            return Vec::new();
        };
        let required = |t: u16| {
            r.tools
                .get(usize::from(t))
                .is_some_and(|t| t.parameters.iter().any(|p| p.required))
        };
        idx.settled_actions(request, &required)
            .into_iter()
            .map(|pin| {
                let t = r.tools.get(usize::from(pin?))?;
                let head = t.cli_template.split('{').next().unwrap_or("").trim();
                (!head.is_empty()).then(|| String::from(head))
            })
            .collect()
    })
    .unwrap_or_default()
}

/// One part of a router-first plan (see [`direct_plan_parts`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirectPart {
    /// A plan-step tool; `cmd` is the step command (name, or name plus the
    /// clause for a `clause_arg` tool).
    Tool { name: String, cmd: String },
    /// A saved skill, with its vetted taskgraph.
    Skill { name: String, dag_json: String },
}

impl DirectPart {
    pub fn name(&self) -> &str {
        match self {
            DirectPart::Tool { name, .. } | DirectPart::Skill { name, .. } => name,
        }
    }
}

/// Router-first plan for `request`, in the order asked, or `None` when the
/// request must go to the planner model (2026-11-19; skills 2026-11-20; see
/// `Index::direct_plan`).
///
/// Tools follow the per-tool rules of [`clause_steps`]: a plan-step tool
/// that sends nothing off the device, argument-free or opted in with
/// `clause_arg` and a clause that passes the argument rule.  A skill
/// qualifies when it needs no parameter: its steps are operator-vetted and
/// saved, which is what makes a multi-step plan safe to run without a
/// model authoring it.
///
/// Confidence, measured on the shipped data 2026-11-19: an argument-free
/// tool, and a skill, must contain EVERY term of its clause ("check the
/// firewall" 1/1, "run a threat scan" 2/2; but "why is the sky blue" 1/3,
/// "delete all logs" 1/3, "restart the device" 1/2 all rank some tool
/// first).  A `clause_arg` tool carries free text in its clause, so it
/// needs `min_hits` of its own words there instead ("query the rag for
/// prostate cancer guidelines" 3/5).
///
/// One part that fails any rule sends the whole request to the model -- a
/// partial direct plan would silently drop the action.
pub fn direct_plan_parts(request: &str) -> Option<Vec<DirectPart>> {
    use super::agent_router::CandidateId;
    with(|r| {
        let picked = r.index.as_ref()?.direct_plan(request)?;
        let mut out = Vec::with_capacity(picked.len());
        for (id, clause, found, total) in picked {
            match id {
                CandidateId::Skill(i) => {
                    let sk = r.skills.get(usize::from(i))?;
                    if found != total || sk.params.iter().any(|p| p.required) {
                        return None;
                    }
                    if out.iter().any(|p: &DirectPart| p.name() == sk.name) {
                        continue;
                    }
                    out.push(DirectPart::Skill {
                        name: sk.name.clone(),
                        dag_json: sk.dag_json.clone(),
                    });
                }
                CandidateId::Tool(i) => {
                    let t = r.tools.get(usize::from(i))?;
                    if !t.plan_step || t.egress {
                        return None;
                    }
                    if !t.parameters.iter().any(|p| p.required) {
                        if found != total {
                            return None;
                        }
                        if !out.iter().any(|p: &DirectPart| p.name() == t.name) {
                            out.push(DirectPart::Tool {
                                name: t.name.clone(),
                                cmd: t.name.clone(),
                            });
                        }
                        continue;
                    }
                    if found < r.config.min_hits {
                        return None;
                    }
                    let clause = clause.trim();
                    let arg_ok = !clause.is_empty()
                        && clause.len() <= 128
                        && clause.chars().all(|c| !c.is_control() && c != ';');
                    if !(t.clause_arg && arg_ok) {
                        return None;
                    }
                    out.push(DirectPart::Tool {
                        name: t.name.clone(),
                        cmd: alloc::format!("{} {clause}", t.name),
                    });
                }
            }
        }
        Some(out)
    })
    .flatten()
}

/// [`direct_plan_parts`] as one runnable manifest of at most `max_steps`
/// steps, plus a label per part for the console (`fw_status`,
/// `skill security-check`).  Tools become one step each; a skill's saved
/// taskgraph is spliced in; `agent_plan::merge_clause_plans` drops repeated
/// commands and keeps the skill's own dependencies.  `None` also when a
/// skill's taskgraph does not parse or the merged plan would exceed
/// `max_steps` -- a truncated skill is not the skill.
pub fn direct_plan_manifest(
    request: &str,
    max_steps: usize,
) -> Option<(super::taskgraph::DagManifest, Vec<String>)> {
    use super::taskgraph::{parse_manifest, DagManifest, DagStep};
    let parts = direct_plan_parts(request)?;
    let mut labels = Vec::with_capacity(parts.len());
    let mut manifests = Vec::with_capacity(parts.len());
    let mut wanted = 0usize;
    for part in &parts {
        match part {
            DirectPart::Tool { name, cmd } => {
                labels.push(name.clone());
                wanted += 1;
                manifests.push(DagManifest {
                    name: name.clone(),
                    steps: alloc::vec![DagStep {
                        id: alloc::format!("run_{name}"),
                        cmd: cmd.clone(),
                        retries: 0,
                        needs: Vec::new(),
                        expect: None,
                    }],
                });
            }
            DirectPart::Skill { name, dag_json } => {
                labels.push(alloc::format!("skill {name}"));
                let m = parse_manifest(dag_json.as_bytes()).ok()?;
                wanted += m.steps.len();
                manifests.push(m);
            }
        }
    }
    let merged = super::agent_plan::merge_clause_plans(&manifests, max_steps);
    // Fewer steps than asked for is fine only when the shortfall is
    // repeated commands; a cap cut is not.
    let mut distinct: Vec<&str> = Vec::new();
    for m in &manifests {
        for st in &m.steps {
            if !distinct.contains(&st.cmd.as_str()) {
                distinct.push(st.cmd.as_str());
            }
        }
    }
    let _ = wanted;
    (merged.steps.len() == distinct.len() && !merged.steps.is_empty()).then_some((merged, labels))
}

/// [`direct_plan_parts`] as `(name, step cmd)` pairs; a skill is
/// `(name, "skill <name>")`.
pub fn direct_plan_steps(request: &str) -> Option<Vec<(String, String)>> {
    Some(
        direct_plan_parts(request)?
            .into_iter()
            .map(|p| match p {
                DirectPart::Tool { name, cmd } => (name, cmd),
                DirectPart::Skill { name, .. } => {
                    let cmd = alloc::format!("skill {name}");
                    (name, cmd)
                }
            })
            .collect(),
    )
}

pub fn clause_tool_names(request: &str) -> Vec<String> {
    with(|r| {
        let Some(idx) = r.index.as_ref() else {
            return Vec::new();
        };
        idx.clause_tools(request)
            .into_iter()
            .filter_map(|i| r.tools.get(usize::from(i)))
            .filter(|t| t.plan_step && !t.egress && !t.parameters.iter().any(|p| p.required))
            .map(|t| t.name.clone())
            .collect()
    })
    .unwrap_or_default()
}

/// Command head (`cli_template` up to its first `{`) of the tool ranked best
/// for one request clause.  Reads only: it picks which step's output answers
/// a question part (`plan_summary::steps_for`), never what may run.
pub fn clause_command_head(clause: &str) -> Option<String> {
    with(|r| {
        let tool = *r.index.as_ref()?.clause_tools(clause).first()?;
        let head = r
            .tools
            .get(usize::from(tool))?
            .cli_template
            .split('{')
            .next()?
            .trim();
        (!head.is_empty()).then(|| String::from(head))
    })
    .flatten()
}

/// The router's own pick for a ONE-part request: command head, and whether
/// the match is strong.  `None` for several parts, a skill, or a tool that
/// holds less than half of the request's words.
///
/// QEMU 2026-12-22: asked "is encryption at rest active", the 0.5B planner
/// ran `vga status` first and never got to the `security` step the router
/// had appended.  Measured that day on 32 typed questions: every pick above
/// half was right but two ("which model is loaded" 2 of 3 words, "how many
/// tasks are running" 3 of 5), below half two of four were wrong.  So half
/// decides only what runs FIRST; strong (three words and two thirds) also
/// ends the loop (`agent_loop::match_answered`).
pub fn request_match(request: &str) -> Option<(String, bool)> {
    if super::agent_router::split_clauses(request).len() != 1 {
        return None;
    }
    with(|r| {
        use super::agent_router::CandidateId;
        let (id, score, found, total) = r.index.as_ref()?.clause_support(request)?;
        let CandidateId::Tool(i) = id else {
            return None;
        };
        let t = r.tools.get(usize::from(i))?;
        if score < r.config.score_floor || found * 2 < total || !t.plan_step || t.egress {
            return None;
        }
        let head = t.cli_template.split('{').next()?.trim();
        (!head.is_empty()).then(|| (String::from(head), found >= 3 && found * 3 >= total * 2))
    })
    .flatten()
}

/// The read-only tools that answer a typed question about this device, one
/// per clause, or `None` when any clause is not certain (2026-12-22: "is the
/// wifi connected" got handbook text, "is encryption at rest active" a model
/// that has no access).  Certain = every word of the clause is in the tool's
/// manifest, words that only say "here, now" aside.  Two thirds was not
/// enough: "how much storage is free" ran `mem`.  Medical tools belong to
/// `console_try_medical_question`.  Whether the agent may run them is the
/// caller's check (the delegation table).  It has already judged that the
/// line asks about this device (`console_predicates::device_question`).
pub fn question_tools(request: &str) -> Option<Vec<String>> {
    use super::agent_router::{split_clauses, without_here_and_now, CandidateId};
    with(|r| {
        let mut out: Vec<String> = Vec::new();
        for clause in split_clauses(request) {
            let clause = without_here_and_now(clause);
            let (id, score, found, total) = r.index.as_ref()?.clause_support(&clause)?;
            let CandidateId::Tool(i) = id else {
                return None;
            };
            let t = r.tools.get(usize::from(i))?;
            if score < r.config.score_floor
                || found != total
                || t.tags.iter().any(|g| g == "medical")
                || !t.plan_step
                || t.egress
                || t.parameters.iter().any(|p| p.required)
            {
                return None;
            }
            if !out.contains(&t.name) {
                out.push(t.name.clone());
            }
        }
        (!out.is_empty()).then_some(out)
    })
    .flatten()
}

/// Installs a registry built from in-memory entries (see
/// `Registry::from_entries`), replacing the current one only on success.
/// The new registry's generation continues past the old one's so a cached
/// grammar mask can never mistake a reload for "unchanged".
pub fn load_from_entries(entries: &[(&str, &[u8])]) -> Result<(usize, usize), &'static str> {
    match Registry::from_entries(entries) {
        Ok(mut reg) => {
            let counts = (reg.tools.len(), reg.skills.len());
            let mut guard = REGISTRY.lock();
            let prev = guard.as_ref().map_or(0, |r| r.generation);
            reg.generation = prev.wrapping_add(1);
            *guard = Some(reg);
            drop(guard);
            *LAST_LOAD_ERROR.lock() = None;
            Ok(counts)
        }
        Err(e) => {
            *LAST_LOAD_ERROR.lock() = Some(e.detail);
            Err(e.reason)
        }
    }
}

/// Reads `<root>/router.json`, every `<root>/tools/*.json`, and every
/// `<root>/skills/<dir>/SKILL.md`, then installs them via
/// `load_from_entries`. Missing `tools`/`skills` directories are an empty
/// catalog, not an error; a missing `router.json` is.
pub fn load_from_fs(root: &str) -> Result<(usize, usize), &'static str> {
    let owned = match collect_fs_entries(root) {
        Ok(v) => v,
        Err(e) => {
            *LAST_LOAD_ERROR.lock() = Some(e.detail);
            return Err(e.reason);
        }
    };
    let refs: Vec<(&str, &[u8])> = owned
        .iter()
        .map(|(p, b)| (p.as_str(), b.as_slice()))
        .collect();
    load_from_entries(&refs)
}

// ── Filesystem I/O (the only part of this module that touches `fs`) ────────

fn fs_reason(e: crate::kernel::fs::FsError) -> &'static str {
    match e {
        crate::kernel::fs::FsError::NameTooLong => "file name too long for the filesystem",
        crate::kernel::fs::FsError::BufferTooSmall => "file too large",
        _ => "filesystem error",
    }
}

/// `Ok(None)` when `path` does not exist; an existing file that cannot be
/// read (e.g. larger than `max`) is an error, never "absent".
fn read_capped(path: &str, max: usize) -> Result<Option<Vec<u8>>, LoadError> {
    match crate::kernel::fs::resolve_path(path) {
        Ok(None) => return Ok(None),
        Ok(Some(_)) => {}
        Err(e) => return Err(LoadError::new(fs_reason(e), String::from(path))),
    }
    let mut buf = alloc::vec![0u8; max];
    let n = crate::kernel::fs::read_file_path(path, &mut buf)
        .map_err(|e| LoadError::new(fs_reason(e), String::from(path)))?;
    buf.truncate(n);
    Ok(Some(buf))
}

/// Names of the entries of `dir` with the given node type; a missing
/// directory lists as empty.
fn list_names(dir: &str, want: crate::kernel::fs::NodeType) -> Result<Vec<String>, LoadError> {
    let inode = match crate::kernel::fs::resolve_path(dir) {
        Ok(Some(i)) => i,
        Ok(None) => return Ok(Vec::new()),
        Err(e) => return Err(LoadError::new(fs_reason(e), String::from(dir))),
    };
    let mut entries = alloc::vec![crate::kernel::fs::DirListEntry::empty(); LIST_MAX_ENTRIES];
    let n = crate::kernel::fs::list_dir(inode, &mut entries)
        .map_err(|e| LoadError::new(fs_reason(e), String::from(dir)))?;
    if n >= entries.len() {
        return Err(LoadError::new("too many files", String::from(dir)));
    }
    let mut out = Vec::new();
    for e in &entries[..n] {
        if e.node_type != want {
            continue;
        }
        let raw = &e.name[..usize::from(e.name_len).min(e.name.len())];
        if let Ok(name) = core::str::from_utf8(raw) {
            out.push(String::from(name));
        }
    }
    Ok(out)
}

fn collect_fs_entries(root: &str) -> Result<Vec<(String, Vec<u8>)>, LoadError> {
    use crate::kernel::fs::NodeType;
    let mut out = Vec::new();
    for dir in [PKG_SIGNED_DIR, PKG_UNSIGNED_DIR, PLAYBOOK_DIR] {
        let base = format!("{root}/{}", dir.trim_end_matches('/'));
        for name in list_names(&base, NodeType::File)? {
            if let Some(bytes) =
                read_capped(&format!("{base}/{name}"), super::package_file::MAX_BYTES)?
            {
                out.push((format!("{dir}{name}"), bytes));
            }
        }
    }
    let router_path = format!("{root}/{ROUTER_FILE}");
    let router = read_capped(&router_path, ROUTER_CONFIG_MAX_BYTES)?
        .ok_or_else(|| LoadError::new("router.json missing", router_path))?;
    out.push((String::from(ROUTER_FILE), router));
    for name in list_names(&format!("{root}/tools"), NodeType::File)? {
        if !name.ends_with(TOOL_SUFFIX) {
            continue;
        }
        let path = format!("{root}/tools/{name}");
        // Listed a moment ago, so absent here means the FS changed under
        // the load — report it rather than skip.
        let bytes = read_capped(&path, TOOL_MANIFEST_MAX_BYTES)?
            .ok_or_else(|| LoadError::new("filesystem error", path))?;
        out.push((format!("tools/{name}"), bytes));
    }
    for dir in list_names(&format!("{root}/skills"), NodeType::Directory)? {
        // A skill directory without SKILL.md holds no skill (the build
        // packer skips the same shape).
        let path = format!("{root}/skills/{dir}/{SKILL_FILE}");
        if let Some(bytes) = read_capped(&path, SKILL_PACKAGE_MAX_BYTES)? {
            out.push((format!("skills/{dir}/{SKILL_FILE}"), bytes));
        }
    }
    Ok(out)
}

/// Deletes `path`; a file that does not exist is already deleted.
fn delete_if_present(path: &str) -> Result<(), &'static str> {
    match crate::kernel::fs::delete_path(path) {
        Ok(()) | Err(crate::kernel::fs::FsError::NotFound) => Ok(()),
        Err(e) => Err(fs_reason(e)),
    }
}

/// Writes the operator-owned file `ROOT/<rel>`: the seed marker line goes
/// FIRST (`agentic_seed::forget_marker`), so a failure leaves the old file
/// intact and at worst un-marked — which the seed installer reads as
/// "operator edit, keep", never as "refresh" (spec §8).
fn write_operator_file(rel: &str, bytes: &[u8]) -> Result<(), &'static str> {
    crate::kernel::agentic_seed::forget_marker(ROOT, rel)?;
    let path = format!("{ROOT}/{rel}");
    if let Some(slash) = path.rfind('/') {
        let _ = crate::kernel::fs::create_dir_path(&path[..slash]);
    }
    crate::kernel::fs::upsert_file_path(&path, bytes)
        .map(|_| ())
        .map_err(fs_reason)
}

/// Deletes the operator-visible file `ROOT/<rel>`, tombstoning its seed
/// marker line FIRST (`agentic_seed::tombstone_marker`): a removed built-in
/// must stay removed across reboots instead of being re-installed by the
/// seed as "absent" (final review 2026-10-11). `agent tool|skill add` of
/// the same name clears the tombstone via `write_operator_file`.
fn remove_operator_file(rel: &str) -> Result<(), &'static str> {
    crate::kernel::agentic_seed::tombstone_marker(ROOT, rel)?;
    delete_if_present(&format!("{ROOT}/{rel}"))
}

/// Deletes an installed workflow's file.  Its marker line is DROPPED, not
/// tombstoned: a tombstone exists to stop the seed re-installing a removed
/// built-in, and a deployed file was never in the seed, so a tombstone per
/// removed name would only accumulate in `.seed-shas`.
fn remove_installed_file(rel: &str) -> Result<(), &'static str> {
    crate::kernel::agentic_seed::forget_marker(ROOT, rel)?;
    delete_if_present(&format!("{ROOT}/{rel}"))
}

/// Is the stored `SKILL.md` at `rel` an installed workflow?  For the repair
/// path (no catalog loaded), where the registry cannot say: the plain skill
/// verbs must not edit or delete a deployed file there either.  A file that
/// no longer parses is judged by its `origin:` line.
fn stored_skill_is_workflow(name: &str, rel: &str) -> bool {
    let Ok(Some(bytes)) = read_capped(&format!("{ROOT}/{rel}"), SKILL_PACKAGE_MAX_BYTES) else {
        return false;
    };
    let Ok(text) = core::str::from_utf8(&bytes) else {
        return false;
    };
    match parse_skill(name, text) {
        Ok(s) => s.origin == SkillOrigin::Workflow,
        Err(_) => text.lines().any(|l| l.trim() == "origin: workflow"),
    }
}

/// Audit resource classes, one per kind of planner configuration (spec
/// §8). `AuditEntry::resource` is `&'static str`, so the per-file path the
/// spec asks for is carried as this class plus the content hash below.
const AUDIT_TOOLS: &str = "agentic/tools";
const AUDIT_SKILLS: &str = "agentic/skills";
const AUDIT_ROUTER: &str = "agentic/router";

/// One `CONFIG_CHANGE/SUCCESS` row for a change that reached the disk.
/// `data_hash` is the first four bytes (big-endian) of SHA-256 over the
/// bytes persisted — for a removal, over the name — so an auditor can match
/// the row to the exact manifest/`SKILL.md`/`router.json` content. User 0 is
/// the console operator: every write path is a console verb (`agent tool|
/// skill …`), whose own authorization already ran. Refused writes change
/// nothing and log nothing here; the CLI records them as failed agent
/// actions.
fn audit(resource: &'static str, content: &[u8]) {
    let d = crate::kernel::crypto::sha256(content);
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::ConfigChange,
        resource,
        crate::kernel::audit::AuditResult::Success,
        u32::from_be_bytes([d[0], d[1], d[2], d[3]]),
    );
}

/// Paths relative to `ROOT` — the key space of the seed marker file.
fn tool_rel(name: &str) -> String {
    format!("tools/{name}{TOOL_SUFFIX}")
}

fn skill_rel(name: &str) -> String {
    format!("skills/{name}/{SKILL_FILE}")
}

fn skill_dir(name: &str) -> String {
    format!("{ROOT}/skills/{name}")
}

/// Repair path (see module docs): with no registry loaded there is nothing
/// to validate collisions against, so the validated file is written and the
/// whole tree is reloaded — the reload applies every cross-file rule.
fn reload() -> Result<(), &'static str> {
    load_from_fs(ROOT).map(|_| ())
}

/// Which existing-name rule a write enforces — the console semantics of
/// `agent tool|skill add` (refuse an existing name, so a typo never
/// clobbers), `edit` (require one, so a typo never creates) and `save`
/// (either). Checked under the registry lock, in the same step as the
/// write.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WriteMode {
    Create,
    Replace,
    Upsert,
}

fn check_mode(exists: bool, mode: WriteMode) -> Result<(), &'static str> {
    match (mode, exists) {
        (WriteMode::Create, true) => Err("exists"),
        (WriteMode::Replace, false) => Err("not found"),
        _ => Ok(()),
    }
}

fn file_exists(rel: &str) -> bool {
    matches!(
        crate::kernel::fs::resolve_path(&format!("{ROOT}/{rel}")),
        Ok(Some(_))
    )
}

/// Persists `t` to `/etc/agentic/tools/<name>.json` and registers it
/// (insert or replace) — `write_tool(t, WriteMode::Upsert)`.
pub fn upsert_tool(t: ToolManifest) -> Result<(), &'static str> {
    write_tool(t, WriteMode::Upsert)
}

/// `upsert_tool` with an existing-name rule. The canonical serialization
/// is re-parsed before anything is written, so a manifest that would not
/// load at the next boot is refused now rather than breaking that boot.
pub fn write_tool(t: ToolManifest, mode: WriteMode) -> Result<(), &'static str> {
    if !valid_name(&t.name) {
        return Err("bad name");
    }
    let mut json = String::new();
    tool_to_json(&t, &mut json);
    match parse_tool(&json) {
        Ok(back) if back == t => {}
        Err(ManifestError::TooLarge) => {
            return Err("tool manifest too large");
        }
        _ => return Err("invalid tool manifest"),
    }
    let rel = tool_rel(&t.name);
    let mut guard = REGISTRY.lock();
    let Some(reg) = guard.as_mut() else {
        drop(guard);
        check_mode(file_exists(&rel), mode)?;
        write_operator_file(&rel, json.as_bytes())?;
        audit(AUDIT_TOOLS, json.as_bytes());
        return reload();
    };
    if reg.tool_owner(&t.name).is_some() {
        return Err(PACKAGE_OWNED);
    }
    check_mode(reg.tools.iter().any(|u| u.name == t.name), mode)?;
    reg.check_tool(&t)?;
    write_operator_file(&rel, json.as_bytes())?;
    audit(AUDIT_TOOLS, json.as_bytes());
    reg.put_tool(t);
    reg.rebuild_index();
    Ok(())
}

pub fn remove_tool(name: &str) -> Result<(), &'static str> {
    if !valid_name(name) {
        return Err("bad name");
    }
    let rel = tool_rel(name);
    let mut guard = REGISTRY.lock();
    let Some(reg) = guard.as_mut() else {
        drop(guard);
        if !file_exists(&rel) {
            return Err("not found");
        }
        remove_operator_file(&rel)?;
        audit(AUDIT_TOOLS, name.as_bytes());
        return reload();
    };
    if !reg.tools.iter().any(|t| t.name == name) {
        return Err("not found");
    }
    if reg.tool_owner(name).is_some() {
        return Err(PACKAGE_OWNED);
    }
    if reg.package_naming(name, false, None).is_some() {
        return Err("tool is named by an installed package");
    }
    // 2026-12-06: a deployed workflow file depends on this tool; removing
    // it would leave a workflow that can only fail.  Remove the workflow
    // first (`agent workflow remove`).
    if reg.tool_used_by_workflow(name).is_some() {
        return Err("tool is used by an installed workflow");
    }
    remove_operator_file(&rel)?;
    audit(AUDIT_TOOLS, name.as_bytes());
    reg.remove_tool(name)
}

/// Validates `markdown` as the `SKILL.md` of skill `name` (`parse_skill`:
/// frontmatter, body budget, taskgraph grammar), persists it to
/// `/etc/agentic/skills/<name>/SKILL.md`, and registers it —
/// `write_skill(name, markdown, WriteMode::Upsert)`.
pub fn upsert_skill(name: &str, markdown: &str) -> Result<(), &'static str> {
    write_skill(name, markdown, WriteMode::Upsert)
}

/// `upsert_skill` with an existing-name rule.
pub fn write_skill(name: &str, markdown: &str, mode: WriteMode) -> Result<(), &'static str> {
    let s = parse_skill(name, markdown).map_err(|_| "invalid SKILL.md")?;
    // 2026-12-06 (workflow file): `origin: workflow` is written only by
    // `install_workflow`.  A hand-written one would forge the label that
    // `agent workflow remove` and the upgrade rule trust.
    if s.origin == SkillOrigin::Workflow {
        return Err("origin is set by agent workflow install");
    }
    let rel = skill_rel(name);
    let mut guard = REGISTRY.lock();
    let Some(reg) = guard.as_mut() else {
        drop(guard);
        if stored_skill_is_workflow(name, &rel) {
            return Err(WORKFLOW_OWNED);
        }
        check_mode(file_exists(&rel), mode)?;
        write_operator_file(&rel, markdown.as_bytes())?;
        audit(AUDIT_SKILLS, markdown.as_bytes());
        return reload();
    };
    if reg.skill_owner(name).is_some() {
        return Err(PACKAGE_OWNED);
    }
    if reg
        .skill(name)
        .is_some_and(|o| o.origin == SkillOrigin::Workflow)
    {
        return Err(WORKFLOW_OWNED);
    }
    check_mode(reg.skill(name).is_some(), mode)?;
    reg.check_skill(&s)?;
    write_operator_file(&rel, markdown.as_bytes())?;
    audit(AUDIT_SKILLS, markdown.as_bytes());
    reg.put_skill(s);
    reg.rebuild_index();
    Ok(())
}

/// Removes the skill's `SKILL.md` (and its seed-marker line), then its directory if
/// that is now empty — an operator file left beside it keeps the directory,
/// which the loader then skips for lack of a `SKILL.md`.
pub fn remove_skill(name: &str) -> Result<(), &'static str> {
    remove_skill_of(name, SkillOrigin::Local)
}

/// Refusal of an `agent skill` verb aimed at an installed workflow.
const WORKFLOW_OWNED: &str = "installed workflow: use agent workflow install|remove";

/// What `agent workflow install` reports on success.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallOutcome {
    pub name: String,
    pub version: String,
    pub publisher: String,
    pub steps: usize,
    pub upgraded: bool,
    /// `(version, publisher)` of the installed workflow this one replaced.
    pub previous: Option<(String, String)>,
}

impl InstallOutcome {
    /// The word the console prints: `installed`, or for a replacement what
    /// actually happened to the version — a downgrade or a change of
    /// publisher must not read as a routine "upgraded".
    pub fn verb(&self) -> &'static str {
        let Some((old, _)) = &self.previous else {
            return "installed";
        };
        let key = |v: &str| -> Vec<u32> { v.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
        match key(&self.version).cmp(&key(old)) {
            core::cmp::Ordering::Greater => "upgraded",
            core::cmp::Ordering::Less => "downgraded",
            core::cmp::Ordering::Equal => "reinstalled",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallError {
    /// The file itself is refused (`WFnn`).
    File(super::workflow_file::WorkflowError),
    /// The file is well-formed but this device refuses it.
    Refused(&'static str),
}

/// Install (or upgrade) a deployed `nxworkflow/1` file: parse, render to
/// `SKILL.md`, check it against the live catalog, persist, audit, register
/// — one step under the registry lock, like `write_skill`.  The audit row
/// is the ordinary `agentic/skills` `CONFIG_CHANGE` over the stored text.
/// Requires a loaded registry: there is no repair path for third-party
/// files (a broken catalog is fixed first, then the workflow installed).
pub fn install_workflow(json: &str) -> Result<InstallOutcome, InstallError> {
    let w = super::workflow_file::parse(json).map_err(InstallError::File)?;
    let markdown = w.to_skill_markdown();
    let s = parse_skill(&w.name, &markdown)
        .map_err(|_| InstallError::Refused("rendered skill did not validate"))?;
    let rel = skill_rel(&w.name);
    let mut guard = REGISTRY.lock();
    let Some(reg) = guard.as_mut() else {
        return Err(InstallError::Refused("agent registry is not loaded"));
    };
    let upgraded = reg
        .workflow_install_check(&w)
        .map_err(InstallError::Refused)?;
    let previous = reg
        .skill(&w.name)
        .map(|o| (o.version.clone(), o.publisher.clone()));
    write_operator_file(&rel, markdown.as_bytes()).map_err(InstallError::Refused)?;
    audit(AUDIT_SKILLS, markdown.as_bytes());
    reg.put_skill(s);
    reg.rebuild_index();
    Ok(InstallOutcome {
        previous,
        name: w.name,
        version: w.version,
        publisher: w.publisher,
        steps: w.steps.len(),
        upgraded,
    })
}

/// Remove an installed workflow.  Refuses anything that is not one
/// (`"not a workflow"`), so this verb can never delete a seed skill.
pub fn remove_workflow(name: &str) -> Result<(), &'static str> {
    remove_skill_of(name, SkillOrigin::Workflow)
}

/// Origin of a registered skill (None = no such skill / nothing loaded).
pub fn skill_origin(name: &str) -> Option<SkillOrigin> {
    with(|r| r.skill(name).map(|s| s.origin)).flatten()
}

/// `agent workflow list`: one line per installed workflow,
/// `name version publisher=<p> (unverified) steps=N`.  Returns the count.
/// The publisher is a LABEL until package signing exists — every listing
/// says so.
pub fn workflow_lines(out: &mut String) -> usize {
    with(|r| {
        let mut n = 0usize;
        for s in r
            .skills
            .iter()
            .filter(|s| s.origin == SkillOrigin::Workflow)
        {
            let steps = super::taskgraph::parse_manifest(s.dag_json.as_bytes())
                .map_or(0, |m| m.steps.len());
            out.push_str(&format!(
                "{} {} publisher={} (unverified) steps={}\n",
                s.name, s.version, s.publisher, steps
            ));
            n += 1;
        }
        for name in &r.skipped_workflows {
            out.push_str(&format!(
                "{name} NOT LOADED (name taken): agent workflow remove {name}\n"
            ));
            n += 1;
        }
        n
    })
    .unwrap_or(0)
}

/// `agent workflow show`: metadata line, description, then one
/// `  <id>: <cmd> needs=<a,b>` line per step.  None = not an installed
/// workflow.
pub fn workflow_show(name: &str) -> Option<String> {
    with(|r| {
        let s = r.skill(name)?;
        if s.origin != SkillOrigin::Workflow {
            return None;
        }
        let m = super::taskgraph::parse_manifest(s.dag_json.as_bytes()).ok()?;
        let mut out = format!(
            "{} {} publisher={} (unverified) steps={} tier={}\n{}\n",
            s.name,
            s.version,
            s.publisher,
            m.steps.len(),
            s.tier.label(),
            s.description
        );
        out.push_str(&format!(
            "  inject {}\n",
            if s.inject == Inject::Never {
                "never"
            } else {
                "on-match"
            }
        ));
        if !s.tags.is_empty() {
            out.push_str(&format!("  tags {}\n", s.tags.join(", ")));
        }
        for e in &s.examples {
            out.push_str(&format!("  example {e}\n"));
        }
        for line in s.guidance.lines() {
            out.push_str(&format!("  guidance {line}\n"));
        }
        for p in &s.params {
            out.push_str(&format!("  input {}\n", p.name));
        }
        for st in &m.steps {
            out.push_str(&format!("  {}: {}", st.id, st.cmd));
            if !st.needs.is_empty() {
                let ids: Vec<&str> = st
                    .needs
                    .iter()
                    .filter_map(|&i| m.steps.get(i as usize).map(|d| d.id.as_str()))
                    .collect();
                out.push_str(&format!(" needs={}", ids.join(",")));
            }
            out.push('\n');
        }
        Some(out)
    })
    .flatten()
}

fn remove_skill_of(name: &str, want: SkillOrigin) -> Result<(), &'static str> {
    if !valid_name(name) {
        return Err("bad name");
    }
    let rel = skill_rel(name);
    let mut guard = REGISTRY.lock();
    let Some(reg) = guard.as_mut() else {
        drop(guard);
        // Repair path (no catalog loaded): origins are unknown, so only the
        // plain skill verb may use it.
        if want == SkillOrigin::Workflow {
            return Err("agent registry is not loaded");
        }
        if !file_exists(&rel) {
            return Err("not found");
        }
        if stored_skill_is_workflow(name, &rel) {
            return Err(WORKFLOW_OWNED);
        }
        remove_operator_file(&rel)?;
        audit(AUDIT_SKILLS, name.as_bytes());
        let _ = crate::kernel::fs::delete_path(&skill_dir(name));
        return reload();
    };
    if reg.skill_owner(name).is_some() {
        return Err(PACKAGE_OWNED);
    }
    if reg.package_naming(name, true, None).is_some() {
        return Err("skill is named by an installed package");
    }
    let Some(origin) = reg.skill(name).map(|s| s.origin) else {
        // A workflow skipped at load (name taken since) is still on disk.
        if want == SkillOrigin::Workflow && reg.skipped_workflows.iter().any(|n| n == name) {
            remove_installed_file(&rel)?;
            audit(AUDIT_SKILLS, name.as_bytes());
            let _ = crate::kernel::fs::delete_path(&skill_dir(name));
            reg.skipped_workflows.retain(|n| n != name);
            return Ok(());
        }
        return Err("not found");
    };
    match (origin, want) {
        (SkillOrigin::Workflow, SkillOrigin::Local) => return Err(WORKFLOW_OWNED),
        (SkillOrigin::Local, SkillOrigin::Workflow) => return Err("not a workflow"),
        _ => {}
    }
    if origin == SkillOrigin::Workflow {
        remove_installed_file(&rel)?;
    } else {
        remove_operator_file(&rel)?;
    }
    audit(AUDIT_SKILLS, name.as_bytes());
    let _ = crate::kernel::fs::delete_path(&skill_dir(name));
    reg.remove_skill(name)
}

// ── agent packages: locked, persisting wrappers ─────────────────────────

const AUDIT_PACKAGES: &str = "agentic/packages";
const AUDIT_AGENTS: &str = "agentic/agents";
const AUDIT_PLAYBOOKS: &str = "agentic/playbooks";
const AUDIT_CHANNELS: &str = "agentic/channels";

/// Why a channel send or read was refused.
pub const CH_UNKNOWN: &str = "no such channel";
pub const CH_NOT_SENDER: &str = "this agent may not send on this channel";
pub const CH_NOT_RECEIVER: &str = "this agent may not read this channel";

/// Send `text` on `channel` as the selected agent (`default` when none).
/// Returns `(sender, seq)`.  Audited with the channel, sender, origin and
/// byte count - never the text.
pub fn channel_send(
    channel: &str,
    text: &str,
    by_operator: bool,
    at_ms: u64,
) -> Result<(String, u64), &'static str> {
    let mut guard = REGISTRY.lock();
    let Some(reg) = guard.as_mut() else {
        return Err("agent registry is not loaded");
    };
    let who = reg.speaker();
    let Some((_, c)) = reg.channel(channel) else {
        return Err(CH_UNKNOWN);
    };
    if !c.send.contains(&who) {
        return Err(CH_NOT_SENDER);
    }
    let seq = reg
        .bus
        .send(channel, &who, by_operator, at_ms, text)
        .map_err(|e| e.reason())?;
    audit(
        AUDIT_CHANNELS,
        format!(
            "send {channel} from={who} origin={} bytes={} seq={seq}",
            if by_operator { "operator" } else { "agent" },
            text.len()
        )
        .as_bytes(),
    );
    Ok((who, seq))
}

/// The unread messages of `channel` for the selected agent (`default` when
/// none); marks them read.  Audited with a count.
pub fn channel_read(
    channel: &str,
) -> Result<(String, super::agent_channel::Delivery), &'static str> {
    let mut guard = REGISTRY.lock();
    let Some(reg) = guard.as_mut() else {
        return Err("agent registry is not loaded");
    };
    let who = reg.speaker();
    let Some((_, c)) = reg.channel(channel) else {
        return Err(CH_UNKNOWN);
    };
    if !c.receive.contains(&who) {
        return Err(CH_NOT_RECEIVER);
    }
    let d = reg.bus.read(channel, &who);
    audit(
        AUDIT_CHANNELS,
        format!(
            "read {channel} by={who} messages={} lost={}",
            d.messages.len(),
            d.lost
        )
        .as_bytes(),
    );
    Ok((who, d))
}

/// Every message `channel` holds, for a person at the console (moves no
/// cursor).  None = no such channel.
pub fn channel_peek(channel: &str) -> Option<Vec<super::agent_channel::Message>> {
    with(|r| r.channel(channel).map(|_| r.bus.peek(channel))).flatten()
}

/// One line per declared channel: package, who sends, who reads, messages
/// held, and the unread count of the agent speaking now when it may read.
pub fn channel_lines(out: &mut String) -> usize {
    with(|r| {
        let who = r.speaker();
        let mut n = 0usize;
        for p in &r.packages {
            for c in &p.pkg.channels {
                out.push_str(&format!(
                    "{} package={} send={} receive={} held={}",
                    c.name,
                    p.pkg.name,
                    c.send.join(","),
                    c.receive.join(","),
                    r.bus.held(&c.name)
                ));
                if c.receive.contains(&who) {
                    out.push_str(&format!(" unread({who})={}", r.bus.unread(&c.name, &who)));
                }
                out.push_str(&format!(" - {}\n", c.description));
                n += 1;
            }
        }
        n
    })
    .unwrap_or(0)
}

/// `(channel, unread)` for every channel the agent speaking now may read
/// and has unread messages on - printed when an agent is selected.
pub fn unread_for_speaker() -> Vec<(String, usize)> {
    with(|r| {
        let who = r.speaker();
        r.packages
            .iter()
            .flat_map(|p| p.pkg.channels.iter())
            .filter(|c| c.receive.contains(&who))
            .map(|c| (c.name.clone(), r.bus.unread(&c.name, &who)))
            .filter(|(_, n)| *n > 0)
            .collect()
    })
    .unwrap_or_default()
}

/// Save a local playbook (or replace the one of the same name): a person's
/// `agent playbook save` of the model's draft.  Audited; the file is the
/// one thing written.
pub fn save_local_playbook(b: &NamedPlaybook) -> Result<(), &'static str> {
    let mut guard = REGISTRY.lock();
    let Some(reg) = guard.as_mut() else {
        return Err("agent registry is not loaded");
    };
    reg.local_playbook_check(b)?;
    let json = super::package_file::local_playbook_json(b);
    write_operator_file(&format!("{PLAYBOOK_DIR}{}.json", b.name), json.as_bytes())?;
    audit(AUDIT_PLAYBOOKS, json.as_bytes());
    reg.local_playbooks.retain(|o| o.name != b.name);
    reg.skipped_playbooks.retain(|o| o != &b.name);
    let at = reg
        .local_playbooks
        .binary_search_by(|o| o.name.as_str().cmp(&b.name))
        .unwrap_or_else(|i| i);
    reg.local_playbooks.insert(at, b.clone());
    clear_approvals();
    Ok(())
}

/// Remove a local playbook (also one left out at load).
pub fn remove_local_playbook(name: &str) -> Result<(), &'static str> {
    if !valid_name(name) {
        return Err("bad name");
    }
    let mut guard = REGISTRY.lock();
    let Some(reg) = guard.as_mut() else {
        return Err("agent registry is not loaded");
    };
    let known = reg.local_playbooks.iter().any(|o| o.name == name)
        || reg.skipped_playbooks.iter().any(|o| o == name);
    if !known {
        return Err("no such local playbook");
    }
    remove_installed_file(&format!("{PLAYBOOK_DIR}{name}.json"))?;
    audit(AUDIT_PLAYBOOKS, name.as_bytes());
    reg.local_playbooks.retain(|o| o.name != name);
    reg.skipped_playbooks.retain(|o| o != name);
    clear_approvals();
    Ok(())
}

/// The device's tools and skills an instruction is about (BM25 route,
/// `k` each, no agent filter), as `name - description` lines for the
/// playbook author's prompt.
pub fn catalog_lines_for(instruction: &str, k: usize) -> String {
    with(|r| {
        let mut out = String::new();
        let Some(rs) = r.index.as_ref().map(|i| i.route(instruction, k)) else {
            return out;
        };
        for &i in &rs.tools {
            if let Some(t) = r.tools.get(usize::from(i)) {
                out.push_str(&format!("{} - {}\n", t.name, t.description));
            }
        }
        for &i in &rs.skills {
            if let Some(sk) = r.skills.get(usize::from(i)) {
                out.push_str(&format!("{} - {}\n", sk.name, sk.description));
            }
        }
        out
    })
    .unwrap_or_default()
}

/// What `agent package install` reports on success.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageOutcome {
    pub name: String,
    pub version: String,
    pub publisher: String,
    pub signed: bool,
    pub previous: Option<String>,
    /// tools, skills + workflows, prompts, policies, agents.
    pub counts: [usize; 7],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackageInstallError {
    /// The manifest itself is refused (`PKnn`).
    File(PackageError),
    /// The manifest is well-formed but this device refuses it.
    Refused(&'static str),
}

fn package_counts(p: &Package) -> [usize; 7] {
    [
        p.tools.len(),
        p.skills.len(),
        p.prompts.len(),
        p.policies.len(),
        p.agents.len(),
        p.playbooks.len(),
        p.channels.len(),
    ]
}

/// Install (or replace) a package: all of it or none of it.  `signed` is
/// the caller's statement that the manifest's signature was verified
/// (`cli.rs` does that with `signed_conf`); a package that needs one is
/// refused without it.  Everything is validated before anything is written,
/// the manifest is ONE file, and the catalog changes in one step under the
/// registry lock — there is no half-installed state to recover from.
pub fn install_package(json: &str, signed: bool) -> Result<PackageOutcome, PackageInstallError> {
    use PackageInstallError::{File, Refused};
    let pkg = super::package_file::parse(json).map_err(File)?;
    if pkg.needs_signature() && !signed {
        return Err(Refused(
            "this package adds tools, prompts, policies, agents, playbooks or channels: it must be signed",
        ));
    }
    let mut guard = REGISTRY.lock();
    let Some(reg) = guard.as_mut() else {
        return Err(Refused("agent registry is not loaded"));
    };
    reg.package_install_check(&pkg).map_err(Refused)?;
    let previous = reg
        .package(&pkg.name)
        .map(|p| (p.pkg.version.clone(), p.signed));
    // Replacing a signed package takes away what it installed — its tools,
    // and the policy that narrows its agent.  That is never done by a
    // manifest nobody signed (security review 2026-12-06).
    let stored_signed = previous.as_ref().is_some_and(|(_, was_signed)| *was_signed)
        || reg.skipped_signed.iter().any(|n| n == &pkg.name);
    if stored_signed && !signed {
        return Err(Refused("a signed package is replaced only by a signed one"));
    }
    write_operator_file(&package_rel(&pkg.name, signed), json.as_bytes()).map_err(Refused)?;
    if let Some((_, was_signed)) = previous {
        if was_signed != signed {
            let _ = remove_installed_file(&package_rel(&pkg.name, was_signed));
        }
    }
    audit(AUDIT_PACKAGES, json.as_bytes());
    let out = PackageOutcome {
        name: pkg.name.clone(),
        version: pkg.version.clone(),
        publisher: pkg.publisher.clone(),
        signed,
        previous: previous.map(|(v, _)| v),
        counts: package_counts(&pkg),
    };
    reg.apply_package(pkg, signed).map_err(Refused)?;
    reg.skipped_packages.retain(|n| n != &out.name);
    reg.skipped_signed.retain(|n| n != &out.name);
    clear_approvals();
    reg.rebuild_index();
    Ok(out)
}

/// Remove a package and everything it installed.  Refused while a tool of
/// it is still used by a workflow or skill from elsewhere.
pub fn remove_package(name: &str) -> Result<(), &'static str> {
    if !valid_name(name) {
        return Err("bad name");
    }
    let mut guard = REGISTRY.lock();
    let Some(reg) = guard.as_mut() else {
        return Err("agent registry is not loaded");
    };
    if reg.skipped_packages.iter().any(|n| n == name) {
        remove_installed_file(&package_rel(name, true))?;
        remove_installed_file(&package_rel(name, false))?;
        audit(AUDIT_PACKAGES, name.as_bytes());
        reg.skipped_packages.retain(|n| n != name);
        reg.skipped_signed.retain(|n| n != name);
        return Ok(());
    }
    let Some(p) = reg.package(name) else {
        return Err("not found");
    };
    if p.pkg
        .tools
        .iter()
        .any(|t| reg.tool_used_outside(&t.name, name))
    {
        return Err("a tool of this package is used by an installed workflow");
    }
    let outside_agent = reg.packages.iter().filter(|o| o.pkg.name != name).any(|o| {
        o.pkg.external_refs().iter().any(|(n, is_skill)| {
            if *is_skill {
                p.pkg.skills.iter().any(|s| s.name == *n)
            } else {
                p.pkg.tools.iter().any(|t| t.name == *n)
            }
        })
    });
    let named_by_channel = reg.packages.iter().filter(|o| o.pkg.name != name).any(|o| {
        p.pkg
            .agents
            .iter()
            .any(|a| o.pkg.channel_names_agent(&a.name))
    });
    if outside_agent
        || named_by_channel
        || p.pkg
            .playbooks
            .iter()
            .any(|b| reg.package_using_playbook(&b.name, name).is_some())
    {
        return Err("another package depends on this one");
    }
    remove_installed_file(&package_rel(name, p.signed))?;
    clear_approvals();
    audit(AUDIT_PACKAGES, name.as_bytes());
    reg.drop_package_items(name);
    reg.rebuild_index();
    Ok(())
}

/// Is the installed package `name` a signed one?  (Replacing or removing
/// it needs the same Admin sign-in its install needed.)
pub fn package_is_signed(name: &str) -> bool {
    with(|r| {
        r.package(name).is_some_and(|p| p.signed) || r.skipped_signed.iter().any(|n| n == name)
    })
    .unwrap_or(false)
}

/// `agent package list`: one line per package.  The publisher stays a
/// label: a signature says the DEVICE's config-signing key accepted the
/// manifest, it does not identify who wrote it.
pub fn package_lines(out: &mut String) -> usize {
    with(|r| {
        for p in &r.packages {
            let c = package_counts(&p.pkg);
            out.push_str(&format!(
                "{} {} publisher={} (unverified) {} tools={} skills={} prompts={} policies={} agents={}\n",
                p.pkg.name,
                p.pkg.version,
                p.pkg.publisher,
                if p.signed { "signed" } else { "unsigned" },
                c[0],
                c[1],
                c[2],
                c[3],
                c[4]
            ));
        }
        for name in &r.skipped_packages {
            out.push_str(&format!(
                "{name} NOT LOADED (no longer fits this device): agent package remove {name}\n"
            ));
        }
        r.packages.len() + r.skipped_packages.len()
    })
    .unwrap_or(0)
}

/// What a parsed package contains, one item per line — printed before an
/// install is confirmed and by `agent package show`.
pub fn package_contents(p: &Package, out: &mut String) {
    for t in &p.tools {
        out.push_str(&format!(
            "  tool {} [{}{}] -> {}\n",
            t.name,
            t.tier.label(),
            if t.egress { ", egress" } else { "" },
            t.cli_template
        ));
    }
    for s in &p.skills {
        out.push_str(&format!("  skill {} steps={}\n", s.name, s.steps.len()));
    }
    for pr in &p.prompts {
        out.push_str(&format!("  prompt {} bytes={}\n", pr.name, pr.text.len()));
    }
    for po in &p.policies {
        out.push_str(&format!(
            "  policy {} tools={} max_tier={} egress={} approval={}\n",
            po.name,
            po.allow_tools.len(),
            po.max_tier.label(),
            if po.egress_deny { "deny" } else { "allow" },
            po.require_approval.len()
        ));
    }
    for a in &p.agents {
        out.push_str(&format!(
            "  agent {} model={} tools={} skills={} max_steps={} plays={} playbooks={}\n",
            a.name,
            a.model,
            a.tools.len(),
            a.skills.len(),
            a.max_steps,
            a.playbook.len(),
            a.playbooks.len()
        ));
        push_plays(&a.playbook, out);
        for n in &a.playbooks {
            out.push_str(&format!("    follows playbook {n}\n"));
        }
    }
    for c in &p.channels {
        out.push_str(&format!(
            "  channel {} send={} receive={} - {}\n",
            c.name,
            c.send.join(","),
            c.receive.join(","),
            c.description
        ));
    }
    for b in &p.playbooks {
        out.push_str(&format!(
            "  playbook {} plays={} - {}\n",
            b.name,
            b.plays.len(),
            b.description
        ));
        push_plays(&b.plays, out);
    }
}

pub fn push_plays(plays: &[Play], out: &mut String) {
    // `when` and the phrases are validated single lines without control
    // characters (package_file::line_ok), like a description.
    for (i, pl) in plays.iter().enumerate() {
        out.push_str(&format!(
            "    play {} -> {} when {}",
            i + 1,
            pl.run,
            pl.when
        ));
        if !pl.matches.is_empty() {
            out.push_str(&format!(" [match: {}]", pl.matches.join(", ")));
        }
        out.push('\n');
    }
}

/// `agent playbook list`: one line per named playbook of every installed
/// package.
pub fn playbook_lines(out: &mut String) -> usize {
    with(|r| {
        let mut n = 0usize;
        for p in &r.packages {
            for b in &p.pkg.playbooks {
                out.push_str(&format!(
                    "{} package={} plays={} - {}\n",
                    b.name,
                    p.pkg.name,
                    b.plays.len(),
                    b.description
                ));
                n += 1;
            }
        }
        for b in &r.local_playbooks {
            out.push_str(&format!(
                "{} local plays={} - {}\n",
                b.name,
                b.plays.len(),
                b.description
            ));
            n += 1;
        }
        for name in &r.skipped_playbooks {
            out.push_str(&format!(
                "{name} NOT LOADED (a play's item is gone): agent playbook remove {name}\n"
            ));
            n += 1;
        }
        n
    })
    .unwrap_or(0)
}

/// `agent playbook show <name>`: a named playbook, or the plays an agent
/// follows (inline then named).  None = neither exists.
pub fn playbook_show(name: &str) -> Option<String> {
    with(|r| {
        if let Some(p) = r
            .packages
            .iter()
            .find(|p| p.pkg.playbook_named(name).is_some())
        {
            let b = p.pkg.playbook_named(name)?;
            let mut out = format!("{} package={} - {}\n", b.name, p.pkg.name, b.description);
            push_plays(&b.plays, &mut out);
            return Some(out);
        }
        if let Some(b) = r.local_playbooks.iter().find(|b| b.name == name) {
            let mut out = format!("{} local - {}\n", b.name, b.description);
            push_plays(&b.plays, &mut out);
            return Some(out);
        }
        let (p, a) = r.agent(name)?;
        let mut out = format!("agent {} package={}", a.name, p.pkg.name);
        for n in &a.playbooks {
            out.push_str(&format!(" +{n}"));
        }
        out.push('\n');
        match r.agent_plays(&p.pkg.name, a) {
            Ok(plays) => push_plays(&plays, &mut out),
            Err(why) => out.push_str(&format!("    {why}\n")),
        }
        Some(out)
    })
    .flatten()
}

/// `agent package show <name>`; None = not an installed package.
pub fn package_show(name: &str) -> Option<String> {
    with(|r| {
        let p = r.package(name)?;
        let mut out = format!(
            "{} {} publisher={} (unverified) {}\n{}\n",
            p.pkg.name,
            p.pkg.version,
            p.pkg.publisher,
            if p.signed { "signed" } else { "unsigned" },
            p.pkg.description
        );
        package_contents(&p.pkg, &mut out);
        Some(out)
    })
    .flatten()
}

/// The model role agent `name` asks for; None = no such agent.
pub fn agent_model(name: &str) -> Option<String> {
    with(|r| r.agent(name).map(|(_, a)| a.model.clone())).flatten()
}

/// Select agent `name` (`None` = back to the built-in agent).  RAM only.
/// The caller has already checked that the agent's model role is loaded.
pub fn use_agent(name: Option<&str>) -> Result<(), &'static str> {
    let mut guard = REGISTRY.lock();
    let Some(reg) = guard.as_mut() else {
        return Err("agent registry is not loaded");
    };
    let Some(name) = name else {
        reg.active = None;
        clear_approvals();
        audit(AUDIT_AGENTS, b"default");
        return Ok(());
    };
    let Some((p, a)) = reg.agent(name) else {
        return Err("no such agent");
    };
    let plays = reg.agent_plays(&p.pkg.name, a)?;
    clear_approvals();
    audit(AUDIT_AGENTS, name.as_bytes());
    reg.active = Some(ActiveAgent {
        package: p.pkg.name.clone(),
        spec: a.clone(),
        policy: a
            .policy
            .as_ref()
            .and_then(|n| p.pkg.policy_named(n))
            .cloned(),
        prompt: a
            .prompt
            .as_ref()
            .and_then(|n| p.pkg.prompt_named(n))
            .map(String::from),
        plays,
    });
    Ok(())
}

/// `(name, package, model role, max_steps)` of the selected agent.
pub fn active_agent() -> Option<(String, String, String, usize)> {
    with(|r| {
        r.active.as_ref().map(|a| {
            (
                a.spec.name.clone(),
                a.package.clone(),
                a.spec.model.clone(),
                a.spec.max_steps,
            )
        })
    })
    .flatten()
}

/// The selected agent's extra instruction text for `request`: its prompt,
/// then its playbook (`AgentSpec::playbook_text`, plays whose trigger is in
/// the request marked).  None when it has neither.
pub fn active_instructions(request: &str) -> Option<String> {
    with(|r| {
        let Some(a) = r.active.as_ref() else {
            // The default agent: its local playbooks only.
            let book = super::package_file::playbook_text(&r.local_plays(), request);
            return (!book.is_empty()).then_some(book);
        };
        let book = super::package_file::playbook_text(&a.plays, request);
        match (&a.prompt, book.is_empty()) {
            (None, true) => None,
            (Some(p), true) => Some(p.clone()),
            (None, false) => Some(book),
            (Some(p), false) => Some(format!("{p}\n{book}")),
        }
    })
    .flatten()
}

/// One line per agent of every installed package (`agent use` with no
/// argument); `*` marks the selected one.
pub fn agent_lines(out: &mut String) -> usize {
    with(|r| {
        let mut n = 0usize;
        for p in &r.packages {
            for a in &p.pkg.agents {
                let on = r.active.as_ref().is_some_and(|x| x.spec.name == a.name);
                out.push_str(&format!(
                    "{} {} package={} model={} - {}\n",
                    if on { "*" } else { " " },
                    a.name,
                    p.pkg.name,
                    a.model,
                    a.description
                ));
                n += 1;
            }
        }
        n
    })
    .unwrap_or(0)
}

/// Approvals a person typed (`agent approve <tool>`), each good for one
/// use.  RAM only, at most 8 waiting.
static APPROVALS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The policy of the package whose skill is running (`package_run_scope`).
static RUN_POLICY: Mutex<Option<Policy>> = Mutex::new(None);

/// While set, a policy check does not spend an approval (a look-ahead that
/// only asks "would this call be allowed", `approval_peek_scope`).
static APPROVAL_PEEK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Ends an [`approval_peek_scope`].
pub struct ApprovalPeekGuard(bool);

impl Drop for ApprovalPeekGuard {
    fn drop(&mut self) {
        APPROVAL_PEEK.store(self.0, core::sync::atomic::Ordering::Relaxed);
    }
}

/// While the guard lives, policy checks look at approvals without using
/// them: for a caller that validates a call now and makes it later.
pub fn approval_peek_scope() -> ApprovalPeekGuard {
    ApprovalPeekGuard(APPROVAL_PEEK.swap(true, core::sync::atomic::Ordering::Relaxed))
}

/// Drop every waiting approval; returns how many there were.  Called when
/// what an approval was given under changes (agent selection, a package
/// installed or removed) and by `agent approve clear`: an approval is for
/// the run the person was looking at, not for whatever comes later.
pub fn clear_approvals() -> usize {
    let mut a = APPROVALS.lock();
    let n = a.len();
    a.clear();
    n
}

/// The tools with an approval waiting (`agent approve` with no name).
pub fn approvals_waiting() -> Vec<String> {
    APPROVALS.lock().clone()
}

pub fn approve(tool: &str) -> Result<(), &'static str> {
    if !with(|r| r.find(tool).is_some_and(|t| t.name == tool)).unwrap_or(false) {
        return Err("no such tool");
    }
    let mut a = APPROVALS.lock();
    if a.len() >= 8 {
        return Err("too many approvals waiting");
    }
    a.push(String::from(tool));
    Ok(())
}

/// Ends a [`package_run_scope`]: restores the policy that was in force.
pub struct RunPolicyGuard(Option<Policy>);

impl Drop for RunPolicyGuard {
    fn drop(&mut self) {
        *RUN_POLICY.lock() = self.0.take();
    }
}

/// While the returned guard lives, the policy of the package that owns
/// skill `skill` (its manifest's top-level `policy`) is in force.  A skill
/// no package owns, or a package without one, changes nothing.
pub fn package_run_scope(skill: &str) -> RunPolicyGuard {
    let policy = with(|r| {
        let p = r.package(r.skill_owner(skill)?)?;
        p.pkg.policy_named(p.pkg.policy.as_deref()?).cloned()
    })
    .flatten();
    let mut cur = RUN_POLICY.lock();
    let prev = cur.clone();
    if policy.is_some() {
        *cur = policy;
    }
    RunPolicyGuard(prev)
}

/// May package skill `skill` be spliced into a plan (the planner picked
/// it)?  `Some(reason)` = no.  Its package's top-level policy is checked
/// for every step here, because a spliced step no longer says where it
/// came from; a step that needs a person's approval cannot be spliced at
/// all — the skill is then run by name, where each call is checked (final
/// review 2026-12-06: the policy held only for `agent skill run`).
pub fn skill_splice_refusal(skill: &str) -> Option<String> {
    with(|r| {
        let p = r.package(r.skill_owner(skill)?)?;
        let policy = p.pkg.policy_named(p.pkg.policy.as_deref()?)?;
        let dag = &r.skill(skill)?.dag_json;
        let m = super::taskgraph::parse_manifest(dag.as_bytes()).ok()?;
        for st in &m.steps {
            let name = st.cmd.split_ascii_whitespace().next().unwrap_or("");
            let Some(t) = r.find(name) else {
                return Some(format!(
                    "policy: {name} refused by {} (tool-not-allowed)",
                    policy.name
                ));
            };
            if let Err(why) = policy.decide(t, true) {
                return Some(format!(
                    "policy: {} refused by {} ({})",
                    t.name,
                    policy.name,
                    why.code()
                ));
            }
            if policy.needs_approval(&t.name) {
                return Some(format!(
                    "policy: {} needs approval under {}: run it by name (agent skill run {skill})",
                    t.name, policy.name
                ));
            }
        }
        None
    })
    .flatten()
}

/// Is any package policy or agent tool list in force right now?
pub fn policy_in_force() -> bool {
    RUN_POLICY.lock().is_some() || with(|r| r.active.is_some()).unwrap_or(false)
}

/// The most recent refusal of [`policy_check`], as the console prints it;
/// taking it clears it.
static LAST_REFUSAL: Mutex<Option<String>> = Mutex::new(None);

pub fn take_policy_refusal() -> Option<String> {
    LAST_REFUSAL.lock().take()
}

/// The tool of the most recent `needs-approval` refusal (2026-12-08): the
/// console holds a y/n question for it instead of making the operator type
/// `agent approve` and then the request again.  Taking it clears it.
static LAST_APPROVAL_WANTED: Mutex<Option<String>> = Mutex::new(None);

pub fn take_approval_wanted() -> Option<String> {
    LAST_APPROVAL_WANTED.lock().take()
}

/// Withdraw one waiting approval of `tool`, if the request it was given for
/// did not use it: an unused approval must not stay behind for a later,
/// unrelated call.  Returns true when one was withdrawn.
pub fn revoke_approval(tool: &str) -> bool {
    let mut a = APPROVALS.lock();
    match a.iter().position(|x| x == tool) {
        Some(i) => {
            a.remove(i);
            true
        }
        None => false,
    }
}

/// Record a refusal decided outside [`policy_check`] (a plan splice).
pub fn set_policy_refusal(text: String) {
    *LAST_REFUSAL.lock() = Some(text);
}

/// Record a refusal of a tool the registry does not hold (`cli.rs`
/// special-cased names) while a policy is in force.
pub fn note_policy_refusal(tool: &str) {
    *LAST_REFUSAL.lock() = Some(format!("policy: {tool} refused (tool-not-allowed)"));
}

/// May tool `name` (canonical name) be called now?  `Err((who, why))`
/// names the policy or agent that refuses.  No policy in force = `Ok`.
pub fn policy_check(name: &str) -> Result<(), (String, Refusal)> {
    let run = RUN_POLICY.lock().clone();
    let verdict = policy_check_inner(name, run.as_ref());
    if let Err((who, why)) = &verdict {
        let hint = if *why == Refusal::NeedsApproval {
            *LAST_APPROVAL_WANTED.lock() = Some(String::from(name));
            format!(": a person may type  agent approve {name}")
        } else {
            String::new()
        };
        *LAST_REFUSAL.lock() = Some(format!(
            "policy: {name} refused by {who} ({}){hint}",
            why.code()
        ));
    }
    verdict
}

fn policy_check_inner(name: &str, run: Option<&Policy>) -> Result<(), (String, Refusal)> {
    with(|r| {
        let Some(t) = r.find(name) else {
            return Ok(());
        };
        r.policy_decide(t, run, &mut |tool| {
            let mut a = APPROVALS.lock();
            match a.iter().position(|x| x == tool) {
                Some(i) => {
                    if !APPROVAL_PEEK.load(core::sync::atomic::Ordering::Relaxed) {
                        a.remove(i);
                    }
                    true
                }
                None => false,
            }
        })
    })
    .unwrap_or(Ok(()))
}

/// `agent tool list`: one `name — description [tier]` line per tool in
/// catalog order, `[tier, not a plan step]` for `plan_step: false`.
/// Returns false (and appends nothing) when no registry is loaded.
pub fn list_lines(out: &mut String) -> bool {
    with(|r| {
        for t in &r.tools {
            out.push_str(&t.name);
            out.push_str(" — ");
            out.push_str(&t.description);
            out.push_str(" [");
            out.push_str(t.tier.label());
            if !t.plan_step {
                out.push_str(", not a plan step");
            }
            out.push_str("]\n");
        }
    })
    .is_some()
}

/// The persisted `SKILL.md` text of a registered skill (`agent skill show`).
pub fn skill_markdown(name: &str) -> Option<String> {
    if !with(|r| r.skill(name).is_some()).unwrap_or(false) {
        return None;
    }
    let path = format!("{ROOT}/{}", skill_rel(name));
    let bytes = read_capped(&path, SKILL_PACKAGE_MAX_BYTES).ok()??;
    String::from_utf8(bytes).ok()
}

/// Validates and persists `/etc/agentic/router.json`, then re-indexes with
/// the new parameters (stopwords change the index, not just ranking).
pub fn set_config(json: &str) -> Result<(), &'static str> {
    let cfg = parse_router_config(json).map_err(|e| match e {
        ManifestError::TooLarge => "router.json too large",
        _ => "invalid router.json",
    })?;
    let mut guard = REGISTRY.lock();
    let Some(reg) = guard.as_mut() else {
        drop(guard);
        write_operator_file(ROUTER_FILE, json.as_bytes())?;
        audit(AUDIT_ROUTER, json.as_bytes());
        return reload();
    };
    write_operator_file(ROUTER_FILE, json.as_bytes())?;
    audit(AUDIT_ROUTER, json.as_bytes());
    reg.set_config(cfg);
    Ok(())
}
