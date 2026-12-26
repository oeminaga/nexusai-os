//! Host tests for the agent world model leaves (2026-12-02).  Mounts the
//! REAL modules via `#[path]`; `world_fact` reaches its JSON reader as
//! `super::json_lite`.  Plan `docs/superpowers/plans/2026-12-01-agent-world-model.md`.

extern crate alloc;

#[path = "../src/kernel/json_lite.rs"]
mod json_lite;
#[path = "../src/kernel/world_fact.rs"]
mod world_fact;

use world_fact::*;

const SHIPPED: &str = include_str!("../.agents/nexusai/world/facts.json");

fn vocab() -> Vocab {
    Vocab::parse(SHIPPED).expect("shipped facts.json must parse")
}

fn sym(s: &str) -> Value {
    Value::Sym(s.into())
}

#[test]
fn shipped_vocab_parses() {
    let v = vocab();
    assert_eq!(v.defs.len(), 22);
    assert_eq!(v.max_facts, 256);
    assert_eq!(v.eventual_window_ms, 10_000);
    assert!(v.lookup("net.link").is_some());
    assert!(v.lookup("llm.slot(primary).loaded").is_some());
    assert!(v.lookup("llm.slot(bogus).loaded").is_none());
    assert!(v.lookup("bus(i2c3).enabled").is_some());
    assert!(v.lookup("vitals.source(bed1,spo2)").is_some());
}

#[test]
fn vocab_round_trip() {
    let v = vocab();
    let mut s = Snapshot::new();
    s.set(&v, "net.link", sym("up")).unwrap();
    s.set(&v, "fs.free_mb", Value::Count(812)).unwrap();
    s.set(&v, "llm.slot(planner).loaded", Value::Bool(true))
        .unwrap();
    s.set(&v, "vitals.source(bed1,spo2)", sym("sensor-unverified"))
        .unwrap();
    s.set(&v, "safety.link", Value::Unknown).unwrap();
    let mut text = String::new();
    s.canonical(&mut text);
    let back = Snapshot::parse_canonical(&v, &text).unwrap();
    assert_eq!(back.facts(), s.facts());
    let mut again = String::new();
    back.canonical(&mut again);
    assert_eq!(text, again);
}

#[test]
fn canonical_is_sorted_and_bounded() {
    let v = vocab();
    let mut s = Snapshot::new();
    for (k, val) in [
        ("usb.share", sym("off")),
        ("agent.autonomy", sym("staged")),
        ("net.link", sym("down")),
        ("fs.mounted", Value::Bool(true)),
    ] {
        s.set(&v, k, val).unwrap();
    }
    // Replace keeps one entry.
    s.set(&v, "net.link", sym("up")).unwrap();
    let mut text = String::new();
    s.canonical(&mut text);
    assert_eq!(
        text,
        "agent.autonomy=staged\nfs.mounted=true\nnet.link=up\nusb.share=off\n"
    );
    for line in text.lines() {
        let (k, val) = line.split_once('=').unwrap();
        assert!(k.len() <= MAX_KEY_BYTES && val.len() <= MAX_VALUE_BYTES);
    }
}

#[test]
fn truncation_is_marked() {
    let json = SHIPPED.replace("\"max_facts\": 256", "\"max_facts\": 3");
    // The vocabulary itself has 22 entries > 3: refused.
    assert_eq!(Vocab::parse(&json).unwrap_err().code(), "WF10");
    let small = r#"{"version":1,"limits":{"max_facts":2},
        "facts":[{"key":"bus(*).enabled","type":"bool","desc":"d"}]}"#;
    let v = Vocab::parse(small).unwrap();
    let mut s = Snapshot::new();
    for b in ["a1", "b2", "c3"] {
        s.set(&v, &format!("bus({b}).enabled"), Value::Bool(true))
            .unwrap();
    }
    assert_eq!(s.len(), 2);
    assert!(s.truncated());
    let mut text = String::new();
    s.canonical(&mut text);
    assert_eq!(
        text,
        "bus(a1).enabled=true\nbus(b2).enabled=true\nworld.truncated=true\n"
    );
    let back = Snapshot::parse_canonical(&v, &text).unwrap();
    assert!(back.truncated());
}

#[test]
fn rejects_unknown_type() {
    let j = r#"{"version":1,"facts":[{"key":"a.b","type":"float","desc":"d"}]}"#;
    assert_eq!(Vocab::parse(j).unwrap_err(), VocabError::BadType(0));
    assert_eq!(VocabError::BadType(0).code(), "WF06");
}

#[test]
fn vocab_refusals_have_stable_codes() {
    let cases: &[(&str, &str)] = &[
        ("not json", "WF01"),
        (r#"{"version":2,"facts":[]}"#, "WF02"),
        (
            r#"{"version":1,"limits":{"max_facts":999},"facts":[]}"#,
            "WF03",
        ),
        (
            r#"{"version":1,"facts":[{"key":"a","type":"bool"}]}"#,
            "WF04",
        ),
        (
            r#"{"version":1,"facts":[{"key":"A.b","type":"bool","desc":"d"}]}"#,
            "WF05",
        ),
        (
            r#"{"version":1,"facts":[{"key":"a","type":"enum","values":["x"],"desc":"d"}]}"#,
            "WF07",
        ),
        (
            r#"{"version":1,"facts":[{"key":"a","type":"enum","values":["x","unknown"],"desc":"d"}]}"#,
            "WF07",
        ),
        (
            r#"{"version":1,"facts":[{"key":"a","type":"bool","desc":"d"},{"key":"a","type":"count","desc":"d"}]}"#,
            "WF08",
        ),
        (
            r#"{"version":1,"facts":[{"key":"vitals.hr(*)","type":"count","desc":"d"}]}"#,
            "WF09",
        ),
        (
            r#"{"version":1,"facts":[{"key":"vitals.note","type":"text","desc":"d"}]}"#,
            "WF09",
        ),
        (
            r#"{"version":1,"facts":[{"key":"a","type":"bool","params":["x"],"desc":"d"}]}"#,
            "WF05",
        ),
    ];
    for (j, code) in cases {
        assert_eq!(Vocab::parse(j).unwrap_err().code(), *code, "{j}");
    }
}

#[test]
fn set_type_checks() {
    let v = vocab();
    let mut s = Snapshot::new();
    assert_eq!(
        s.set(&v, "net.link", sym("sideways")),
        Err(SetError::NotInEnum)
    );
    assert_eq!(
        s.set(&v, "net.link", Value::Bool(true)),
        Err(SetError::WrongType)
    );
    assert_eq!(
        s.set(&v, "nope.fact", Value::Bool(true)),
        Err(SetError::NoSuchFact)
    );
    assert_eq!(
        s.set(&v, "llm.slot(bogus).loaded", Value::Bool(true)),
        Err(SetError::BadParam)
    );
    assert_eq!(
        s.set(&v, "bus(I2C).enabled", Value::Bool(true)),
        Err(SetError::BadParam)
    );
    assert!(s.is_empty());
}

#[test]
fn vitals_have_no_numbers() {
    // PHI rule: a vitals fact can only hold a source symbol.
    let v = vocab();
    let mut s = Snapshot::new();
    assert_eq!(
        s.set(&v, "vitals.source(bed1,spo2)", Value::Count(97)),
        Err(SetError::WrongType)
    );
    assert_eq!(
        s.set(&v, "vitals.source(bed1,spo2)", sym("97")),
        Err(SetError::NotInEnum)
    );
    s.set(&v, "vitals.source(bed1,spo2)", sym("sim")).unwrap();
    let mut text = String::new();
    s.canonical(&mut text);
    for line in text.lines().filter(|l| l.starts_with("vitals.")) {
        let val = line.split_once('=').unwrap().1;
        assert!(!val.bytes().any(|c| c.is_ascii_digit()), "{line}");
    }
}

#[test]
fn parse_canonical_is_strict() {
    let v = vocab();
    assert!(Snapshot::parse_canonical(&v, "net.link=up\nfs.mounted=true\n").is_err()); // unsorted
    assert!(Snapshot::parse_canonical(&v, "net.link=up\nnet.link=up\n").is_err()); // duplicate
    assert!(Snapshot::parse_canonical(&v, "net.link\n").is_err());
    assert!(Snapshot::parse_canonical(&v, "fs.free_mb=-1\n").is_err());
    let s = Snapshot::parse_canonical(&v, "fs.mounted=unknown\nnet.link=up\n").unwrap();
    assert_eq!(s.get("fs.mounted"), Some(&Value::Unknown));
}

// ---- Task 2: plan simulation (world_sim) ----

#[path = "../src/kernel/world_sim.rs"]
mod world_sim;

use world_sim::*;

fn tm(v: &Vocab, pre: &[&str], eff: &[(&str, When)]) -> ToolModel {
    ToolModel {
        pre: pre.iter().map(|c| parse_cond(v, c).unwrap()).collect(),
        eff: eff
            .iter()
            .map(|(e, w)| parse_effect(v, e, *w).unwrap())
            .collect(),
    }
}

fn base(v: &Vocab) -> Snapshot {
    let mut s = Snapshot::new();
    s.set(v, "net.link", sym("up")).unwrap();
    s.set(v, "net.time_synced", Value::Bool(false)).unwrap();
    s.set(v, "fs.free_mb", Value::Count(100)).unwrap();
    s.set(v, "llm.slot(planner).loaded", Value::Bool(false))
        .unwrap();
    s
}

#[test]
fn happy_path_all_ok() {
    let v = vocab();
    let open = tm(
        &v,
        &["fs.free_mb >= 16"],
        &[("set llm.slot(planner).loaded = true", When::Now)],
    );
    let ask = tm(&v, &["llm.slot(planner).loaded = true"], &[]);
    let out = simulate(&base(&v), &v, &[Some(&open), Some(&ask)]);
    assert_eq!(out, vec![StepVerdict::Ok, StepVerdict::Ok]);
}

#[test]
fn unknown_fact_is_unchecked_not_fail() {
    let v = vocab();
    let mut s = base(&v);
    s.set(&v, "net.link", Value::Unknown).unwrap();
    let sync = tm(&v, &["net.link = up"], &[]);
    let missing = tm(&v, &["safety.link = up"], &[]); // fact absent entirely
    let out = simulate(&s, &v, &[Some(&sync), Some(&missing)]);
    assert_eq!(
        out,
        vec![
            StepVerdict::Unchecked { cond: 0 },
            StepVerdict::Unchecked { cond: 0 }
        ]
    );
    assert!(!out[0].blocks_when_enforced());
}

#[test]
fn effect_of_earlier_step_breaks_later_precondition() {
    let v = vocab();
    let down = tm(&v, &[], &[("set net.link = down", When::Now)]);
    let sync = tm(
        &v,
        &["net.link = up"],
        &[("set net.time_synced = true", When::Eventually)],
    );
    let out = simulate(&base(&v), &v, &[Some(&down), Some(&sync)]);
    assert_eq!(out[0], StepVerdict::Ok);
    assert_eq!(
        out[1],
        StepVerdict::Fail {
            cond: 0,
            now: sym("down")
        }
    );
    assert!(out[1].blocks_when_enforced());
}

#[test]
fn failed_step_makes_its_effects_unknown() {
    let v = vocab();
    let down = tm(&v, &[], &[("set net.link = down", When::Now)]);
    let sync = tm(
        &v,
        &["net.link = up"],
        &[("set net.time_synced = true", When::Now)],
    );
    let needs_time = tm(&v, &["net.time_synced = true"], &[]);
    let out = simulate(
        &base(&v),
        &v,
        &[Some(&down), Some(&sync), Some(&needs_time)],
    );
    assert_eq!(out[2], StepVerdict::Unchecked { cond: 0 });
}

#[test]
fn tool_without_model_is_nomodel() {
    let v = vocab();
    let out = simulate(&base(&v), &v, &[None]);
    assert_eq!(out, vec![StepVerdict::NoModel]);
}

#[test]
fn eventual_effect_satisfies_later_precondition() {
    let v = vocab();
    let sync = tm(
        &v,
        &["net.link = up"],
        &[("set net.time_synced = true", When::Eventually)],
    );
    let needs_time = tm(&v, &["net.time_synced = true"], &[]);
    let out = simulate(&base(&v), &v, &[Some(&sync), Some(&needs_time)]);
    assert_eq!(out, vec![StepVerdict::Ok, StepVerdict::OkPending]);
}

#[test]
fn clear_and_incr_effects() {
    let v = vocab();
    let unload = tm(
        &v,
        &[],
        &[
            ("clear llm.slot(planner).loaded", When::Now),
            ("incr fs.free_mb 50", When::Now),
        ],
    );
    let needs = tm(
        &v,
        &["llm.slot(planner).loaded != true", "fs.free_mb >= 150"],
        &[],
    );
    let out = simulate(&base(&v), &v, &[Some(&unload), Some(&needs)]);
    assert_eq!(out, vec![StepVerdict::Ok, StepVerdict::Ok]);
}

#[test]
fn simulate_does_not_mutate_input() {
    let v = vocab();
    let s = base(&v);
    let down = tm(&v, &[], &[("set net.link = down", When::Now)]);
    simulate(&s, &v, &[Some(&down)]);
    assert_eq!(s.get("net.link"), Some(&sym("up")));
}

#[test]
fn shield_applicable_filters_known_false_only() {
    let v = vocab();
    let mut s = base(&v);
    s.set(&v, "net.link", sym("down")).unwrap();
    let sync = tm(&v, &["net.link = up"], &[]);
    let usb = tm(&v, &["usb.share = off"], &[]); // unknown -> allowed
    assert_eq!(
        applicable(&s, &[Some(&sync), Some(&usb), None]),
        vec![false, true, true]
    );
}

#[test]
fn cond_and_effect_parsing_is_strict() {
    let v = vocab();
    for bad in [
        "net.link == up",
        "net.link = sideways",
        "net.link >= up",
        "net.link = unknown",
        "nope = 1",
        "net.link = up extra",
        "fs.free_mb >= -3",
    ] {
        assert!(parse_cond(&v, bad).is_err(), "{bad}");
    }
    for bad in [
        "set net.link up",
        "set net.link = unknown",
        "incr net.link 1",
        "clear",
        "drop net.link",
    ] {
        assert!(parse_effect(&v, bad, When::Now).is_err(), "{bad}");
    }
}

// ---- Task 3: manifest preconditions / effects ----

#[allow(dead_code)]
#[path = "../src/kernel/agent_manifest.rs"]
mod agent_manifest;
#[path = "../src/kernel/frontmatter.rs"]
mod frontmatter;
#[path = "../src/kernel/graph.rs"]
mod graph;
#[path = "../src/kernel/plan_template.rs"]
mod plan_template;
#[path = "../src/kernel/taskgraph.rs"]
mod taskgraph;

fn model_of(v: &Vocab, json: &str) -> Result<ToolModel, WmError> {
    let t = agent_manifest::parse_tool(json).expect("manifest parses");
    let pre: Vec<&str> = t.world.preconditions.iter().map(String::as_str).collect();
    let eff: Vec<(&str, bool)> = t
        .world
        .effects
        .iter()
        .map(|(e, w)| (e.as_str(), *w))
        .collect();
    tool_model(v, &pre, &eff)
}

const BASE_TOOL: &str = r#""name":"t1","description":"d","cli_template":"t1","tier":"staged""#;

#[test]
fn manifest_effects_parse() {
    let v = vocab();
    let j = format!(
        r#"{{{BASE_TOOL},"preconditions":["net.link = up","fs.free_mb >= 16"],
        "effects":[{{"do":"set net.time_synced = true","when":"eventually"}},{{"do":"clear llm.slot(primary).loaded"}}]}}"#
    );
    let m = model_of(&v, &j).unwrap();
    assert_eq!(m.pre.len(), 2);
    assert_eq!(m.eff[0].when, When::Eventually);
    assert_eq!(m.eff[1].when, When::Now);
    // No world fields = empty model (NoModel at plan time).
    let plain = agent_manifest::parse_tool(&format!("{{{BASE_TOOL}}}")).unwrap();
    assert_eq!(plain.world, agent_manifest::WorldSpec::default());
}

#[test]
fn malformed_effect_rejected_with_code() {
    let v = vocab();
    let cases: &[(&str, &str)] = &[
        (r#""preconditions":["net.link == up"]"#, "WM01"),
        (r#""preconditions":["nope.fact = up"]"#, "WM02"),
        (r#""effects":[{"do":"set net.link up"}]"#, "WM03"),
        (
            r#""effects":[{"do":"set net.link = up"},{"do":"set net.link = down"}]"#,
            "WM05",
        ),
    ];
    for (extra, code) in cases {
        let j = format!("{{{BASE_TOOL},{extra}}}");
        assert_eq!(model_of(&v, &j).unwrap_err().code(), *code, "{extra}");
    }
    let nine: Vec<String> = (0..9).map(|_| r#""net.link = up""#.to_string()).collect();
    assert_eq!(
        tool_model(&v, &vec!["net.link = up"; 9], &[])
            .unwrap_err()
            .code(),
        "WM04"
    );
    // Shape errors are manifest errors (parse_tool), not model errors.
    for extra in [
        format!(r#""preconditions":[{}]"#, nine.join(",")),
        r#""effects":[{"do":"set net.link = up","when":"later"}]"#.to_string(),
        r#""effects":[{"do":"set net.link = up","why":"x"}]"#.to_string(),
        r#""preconditions":["bus({arg}).enabled = true"]"#.to_string(),
    ] {
        assert!(
            agent_manifest::parse_tool(&format!("{{{BASE_TOOL},{extra}}}")).is_err(),
            "{extra}"
        );
    }
}

#[test]
fn shipped_tool_models_fit_vocabulary() {
    let v = vocab();
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/.agents/nexusai/tools");
    for ent in std::fs::read_dir(dir).unwrap() {
        let p = ent.unwrap().path();
        let txt = std::fs::read_to_string(&p).unwrap();
        model_of(&v, &txt).unwrap_or_else(|e| panic!("{}: {}", p.display(), e.code()));
        // Every shipped tool states what it changes, `[]` = nothing, so a
        // plan step without a model is one an operator added.
        let t = agent_manifest::parse_tool(&txt).unwrap();
        assert!(t.world.declared, "{}: no \"effects\"", p.display());
    }
}

#[test]
fn empty_effect_list_is_a_declaration() {
    let v = vocab();
    let j = format!(r#"{{{BASE_TOOL},"effects":[]}}"#);
    let t = agent_manifest::parse_tool(&j).unwrap();
    assert!(t.world.declared && t.world.effects.is_empty());
    let m = model_of(&v, &j).unwrap();
    assert_eq!(simulate(&base(&v), &v, &[Some(&m)]), vec![StepVerdict::Ok]);
}

#[test]
fn touched_fact_is_unknown_afterwards() {
    let v = vocab();
    let t = tm(&v, &[], &[("touch net.link", When::Now)]);
    let needs = tm(&v, &["net.link = up"], &[]);
    let out = simulate(&base(&v), &v, &[Some(&t), Some(&needs)]);
    assert_eq!(out[1], StepVerdict::Unchecked { cond: 0 });
    // Nothing to compare after the run either.
    let mut post = base(&v);
    post.set(&v, "net.link", sym("down")).unwrap();
    let r = world_diff::compare(&base(&v), &post, &v, &[0], &[Some(&t)], &[true]);
    assert!(r.drift.is_empty() && r.pending.is_empty());
    assert!(parse_effect(&v, "touch net.link = up", When::Now).is_err());
}

#[test]
fn step_the_autonomy_level_refuses_is_denied_and_changes_nothing() {
    let v = vocab();
    let down = tm(&v, &[], &[("set net.link = down", When::Now)]);
    let needs = tm(&v, &["net.link = up"], &[]);
    let steps = [Some(&down), Some(&needs), None];
    let out = simulate_gated(&base(&v), &v, &steps, &[true, false, true]);
    assert_eq!(out[0], StepVerdict::Denied);
    assert!(out[0].blocks_when_enforced());
    assert_eq!(out[1], StepVerdict::Ok, "a refused step never ran");
    assert_eq!(out[2], StepVerdict::Denied);
    assert_eq!(
        out.iter().map(StepVerdict::letter).collect::<String>(),
        "dkd"
    );
    // Ungated = the plain simulation.
    assert_eq!(
        simulate(&base(&v), &v, &steps),
        simulate_gated(&base(&v), &v, &steps, &[])
    );
}

// ---- Task 5: predicted vs observed (world_diff) ----

#[path = "../src/kernel/world_diff.rs"]
mod world_diff;

#[test]
fn diff_reports_missed_now_effect() {
    let v = vocab();
    let pre = base(&v);
    let unload = tm(
        &v,
        &[],
        &[
            ("clear llm.slot(planner).loaded", When::Now),
            ("set net.link = down", When::Now),
        ],
    );
    let mut observed = pre.clone();
    observed.set(&v, "net.link", sym("down")).unwrap(); // happened
    observed
        .set(&v, "llm.slot(planner).loaded", Value::Bool(true))
        .unwrap(); // did not
    let r = world_diff::compare(&pre, &observed, &v, &[0], &[Some(&unload)], &[true]);
    assert_eq!(r.checked, 2);
    assert_eq!(r.drift.len(), 1);
    assert_eq!(r.drift[0].key, "llm.slot(planner).loaded");
    assert_eq!(r.drift[0].expected, Value::Bool(false));
    assert!(r.pending.is_empty());
}

#[test]
fn eventual_effect_within_window() {
    // Not yet true right after the run: pending, never drift.
    let v = vocab();
    let pre = base(&v);
    let sync = tm(&v, &[], &[("set net.time_synced = true", When::Eventually)]);
    let r = world_diff::compare(&pre, &pre, &v, &[0], &[Some(&sync)], &[true]);
    assert!(r.drift.is_empty());
    assert_eq!(r.pending.len(), 1);
}

#[test]
fn failed_or_unmodelled_steps_predict_nothing() {
    let v = vocab();
    let pre = base(&v);
    let down = tm(&v, &[], &[("set net.link = down", When::Now)]);
    let r = world_diff::compare(
        &pre,
        &pre,
        &v,
        &[0, 1],
        &[Some(&down), None],
        &[false, true],
    );
    assert_eq!(r, world_diff::DiffReport::default());
}

#[test]
fn last_writer_wins_and_unknown_is_unchecked() {
    let v = vocab();
    let pre = base(&v);
    let open = tm(
        &v,
        &[],
        &[("set llm.slot(planner).loaded = true", When::Now)],
    );
    let close = tm(&v, &[], &[("clear llm.slot(planner).loaded", When::Now)]);
    let r = world_diff::compare(
        &pre,
        &pre,
        &v,
        &[0, 1],
        &[Some(&open), Some(&close)],
        &[true, true],
    );
    assert_eq!(r.checked, 1);
    assert!(r.drift.is_empty(), "{r:?}");
    let mut unk = pre.clone();
    unk.set(&v, "llm.slot(planner).loaded", Value::Unknown)
        .unwrap();
    let r = world_diff::compare(&pre, &unk, &v, &[0], &[Some(&open)], &[true]);
    assert!(r.drift.is_empty() && r.pending.is_empty());
}

// ---- Task 6: transition rows + feature layout (world_features) ----

#[path = "../src/kernel/world_features.rs"]
mod world_features;

use world_features::Outcome;

#[test]
fn feature_layout_matches_python_fixture() {
    let v = vocab();
    let snap_txt = include_str!("fixtures/world/features/snapshot.txt");
    let s = Snapshot::parse_canonical(&v, snap_txt).unwrap();
    assert_eq!(
        world_features::render_encoding(&v, &s),
        include_str!("fixtures/world/features/expected.txt"),
        "kernel encoding drifted from tools/world_features.py (re-run --fixture only on purpose)"
    );
}

#[test]
fn squash_is_exact_at_powers_of_two_and_monotone() {
    assert_eq!(world_features::squash(0), 0.0);
    assert_eq!(world_features::squash(1), 1.0);
    assert_eq!(world_features::squash(3), 2.0);
    assert_eq!(world_features::squash(1023), 10.0);
    assert_eq!(world_features::squash(u32::MAX), 32.0);
    let mut last = -1.0;
    for n in 0..5000 {
        let x = world_features::squash(n);
        assert!(x > last);
        last = x;
    }
}

#[test]
fn arg_classes() {
    for (a, c) in [
        ("", "none"),
        ("  ", "none"),
        ("128", "number"),
        ("/var/log/audit.log", "path"),
        ("berlin", "word"),
        ("what is my blood pressure", "text"),
    ] {
        assert_eq!(world_features::arg_class(a), c, "{a}");
    }
}

#[test]
fn transition_row_has_no_arg_text() {
    let v = vocab();
    let pre = base(&v);
    let mut post = pre.clone();
    post.set(&v, "llm.slot(planner).loaded", Value::Bool(true))
        .unwrap();
    let row = world_features::format_row(
        42,
        "llm_ask",
        "patient john doe has chest pain",
        true,
        Outcome::Fail,
        17,
        &pre,
        &post,
    );
    assert!(
        row.starts_with("W1 ms=42 tool=llm_ask arg=text src=plan out=fail dur=17 | "),
        "{row}"
    );
    for w in ["john", "doe", "chest", "pain", "patient"] {
        assert!(!row.contains(w), "{row}");
    }
    // Change block holds exactly the changed fact.
    let chg = row.rsplit(" |").next().unwrap();
    assert_eq!(chg, " llm.slot(planner).loaded=true");
}

#[test]
fn unchanged_post_gives_empty_change_block() {
    let v = vocab();
    let pre = base(&v);
    let row = world_features::format_row(1, "fs_status", "", false, Outcome::Ok, 0, &pre, &pre);
    assert!(row.ends_with(" |"), "{row}");
}

// ---- Task 8: calibrated per-tool success (world_stats) ----

#[path = "../src/kernel/world_stats.rs"]
mod world_stats;

use world_stats::{DeviceCounts, Thresholds, Verdict};

const TH: &str = r#"{"version":1,"min_n":10,"ask_below_milli":800,
  "tools":{"good":{"ok":95,"n":100,"dur_p50_ms":3,"dur_p90_ms":9},
           "flaky":{"ok":50,"n":100,"dur_p50_ms":1,"dur_p90_ms":2},
           "rare":{"ok":3,"n":3,"dur_p50_ms":1,"dur_p90_ms":1}}}"#;

#[test]
fn estimate_act_ask_insufficient() {
    let th = Thresholds::parse(TH).unwrap();
    let dev = DeviceCounts::default();
    let g = th.estimate(&dev, "good", "none").unwrap();
    assert_eq!((g.p_ok_milli, g.n, g.verdict), (941, 100, Verdict::Act)); // 96/102
    assert_eq!(
        th.estimate(&dev, "flaky", "none").unwrap().verdict,
        Verdict::Ask
    );
    assert_eq!(
        th.estimate(&dev, "rare", "none").unwrap().verdict,
        Verdict::Insufficient
    );
    assert!(th.estimate(&dev, "unknown_tool", "none").is_none());
}

#[test]
fn device_update_bounded_by_prior() {
    let th = Thresholds::parse(TH).unwrap();
    let mut dev = DeviceCounts::default();
    for _ in 0..10_000 {
        dev.record("good", "none", false); // the device sees nothing but failures
    }
    let e = th.estimate(&dev, "good", "none").unwrap();
    // Device weight capped at the shipped n=100: (95+0+1)/(200+2).
    assert_eq!((e.n, e.p_ok_milli), (200, 475));
    assert!(e.p_ok_milli >= 941 / 2 - 1, "moved more than half-way");
}

#[test]
fn threshold_file_refusals() {
    for (bad, code) in [
        ("nope", "WS01 json"),
        (r#"{"version":2}"#, "WS01 version"),
        (
            r#"{"version":1,"min_n":10,"ask_below_milli":5000,"tools":{}}"#,
            "WS02 field",
        ),
        (
            r#"{"version":1,"min_n":10,"ask_below_milli":800,"tools":{"x":{"ok":5,"n":4,"dur_p50_ms":1,"dur_p90_ms":1}}}"#,
            "WS03 prior",
        ),
        (
            r#"{"version":1,"min_n":10,"ask_below_milli":800,"tools":{"x":{"ok":1.5,"n":4,"dur_p50_ms":1,"dur_p90_ms":1}}}"#,
            "WS02 field",
        ),
    ] {
        assert_eq!(Thresholds::parse(bad).unwrap_err(), code, "{bad}");
    }
}

#[test]
fn shipped_thresholds_parse_and_cover_shipped_tools() {
    let th = Thresholds::parse(include_str!("../.agents/nexusai/world/thresholds.json"))
        .expect("shipped thresholds.json");
    assert!(th.ask_below_milli <= 1000);
    assert!(th.tools.len() >= 20, "{} tools", th.tools.len());
    assert!(th.prior("fs_status").is_some());
}

#[test]
fn shipped_prior_blames_no_tool_for_the_qemu_corpus() {
    // The corpus guest has no model: that is `llm.selected` / the loaded
    // slot (facts), not a success rate of the tool.
    let th = Thresholds::parse(include_str!("../.agents/nexusai/world/thresholds.json")).unwrap();
    let dev = DeviceCounts::default();
    for tool in [
        "llm_open",
        "llm_ask",
        "llm_verify",
        "dwmmc_info",
        "rec_list",
    ] {
        let e = th.estimate(&dev, tool, "none");
        assert!(
            e.is_none_or(|e| e.verdict != Verdict::Ask),
            "{tool}: {e:?} below {}",
            th.ask_below_milli
        );
    }
}

#[test]
fn argument_class_has_its_own_counts() {
    let th = Thresholds::parse(
        r#"{"version":1,"min_n":10,"ask_below_milli":500,"tools":{"t":
        {"ok":50,"n":100,"dur_p50_ms":1,"dur_p90_ms":2,
         "args":{"path":{"ok":48,"n":50},"word":{"ok":0,"n":40},"text":{"ok":0,"n":3}}}}}"#,
    )
    .unwrap();
    let mut dev = DeviceCounts::default();
    let v = |dev: &DeviceCounts, a: &str| th.estimate(dev, "t", a).unwrap();
    // Tool rate 51/102 = 0.500; path (48 + 1)/52, word (0 + 1)/42.
    assert_eq!(v(&dev, "path").p_ok_milli, 942);
    assert_eq!(v(&dev, "word").p_ok_milli, 23);
    assert_eq!(v(&dev, "word").verdict, Verdict::Ask);
    // Three rows move the tool's rate only part of the way: (0 + 1)/5.
    assert_eq!(v(&dev, "text").p_ok_milli, 200);
    // No rows of that class: the tool's own rate.
    assert_eq!(v(&dev, "number").p_ok_milli, 500);
    // Device evidence for one class: capped at its shipped rows, and another
    // class moves only through the tool's rate.
    for _ in 0..1000 {
        dev.record("t", "word", true);
    }
    assert_eq!(v(&dev, "word").n, 80);
    assert!(v(&dev, "word").p_ok_milli < 520);
    assert_eq!(v(&dev, "path").n, 50);
    assert!(v(&dev, "path").p_ok_milli < 960);
    // A typed workflow command only queues a job.
    assert!(!world_stats::is_evidence("agent_workflow_scan", false));
    assert!(world_stats::is_evidence("agent_workflow_scan", true));
    assert!(world_stats::is_evidence("fs_status", false));
    // A cell may not hold more rows than its tool.
    let bad = r#"{"version":1,"min_n":1,"ask_below_milli":1,"tools":{"t":
        {"ok":1,"n":2,"dur_p50_ms":1,"dur_p90_ms":2,"args":{"path":{"ok":1,"n":3}}}}}"#;
    assert_eq!(Thresholds::parse(bad).unwrap_err(), "WS03 prior");
}

// ---- Task 10: World block in the planner prompt (plan_template) ----

#[test]
fn world_block_is_below_tools_and_keeps_the_stable_prefix() {
    let dir = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/.agents/nexusai/prompts/planner/"
    );
    let read = |f: &str| std::fs::read_to_string(format!("{dir}{f}")).unwrap();
    let (system, schema, rules, example, layout) = (
        read("system.md"),
        read("schema.md"),
        read("rules.md"),
        read("example.md"),
        read("layout.md"),
    );
    let parts = plan_template::PromptParts {
        system: &system,
        schema: &schema,
        rules: &rules,
        example: &example,
        layout: &layout,
    };
    let tool = || plan_template::Candidate {
        name: "net_reach",
        line: "net_reach <host> — reachability probe".into(),
        body: "",
        takes_arg: true,
        egress: true,
    };
    let world = "World (device state now; do not plan a step these facts rule out):\nnet.link=down";
    let (mut a, mut b) = (String::new(), String::new());
    let ra = plan_template::assemble_with_world(
        &parts,
        &[tool()],
        &[],
        "reach the gateway",
        "",
        1900,
        400,
        &mut a,
    )
    .unwrap();
    let rb = plan_template::assemble_with_world(
        &parts,
        &[tool()],
        &[],
        "reach the gateway",
        world,
        1900,
        400,
        &mut b,
    )
    .unwrap();
    assert_eq!(
        a[..ra.stable],
        b[..rb.stable],
        "World changed the cached prefix"
    );
    let w = b.find("net.link=down").unwrap();
    assert!(
        w > rb.stable && w < b.find("Request:").unwrap(),
        "World must sit between Tools: and Request:"
    );
    assert!(!a.contains("World ("), "empty World renders nothing");
}

// ---- Device behaviour rows (2026-12-26) ----

#[path = "../src/kernel/world_device.rs"]
mod world_device;

const DEVICE_FACTS: &str = include_str!("../assets/world/device_facts.json");

fn device_snap(v: &Vocab, state: &str, received: u32) -> Snapshot {
    let mut s = Snapshot::new();
    s.set(v, "sensor.state", sym("none")).unwrap();
    s.set(v, "peer(ieee11073).state", sym(state)).unwrap();
    s.set(v, "peer(ieee11073).received", Value::Count(received))
        .unwrap();
    s
}

#[test]
fn device_rows_follow_states_not_counts() {
    use world_device::{Event, Recorder, BEAT_MS};
    let v = Vocab::parse(DEVICE_FACTS).expect("shipped device_facts.json must parse");
    let mut r = Recorder::new();
    assert_eq!(
        r.step(1_000, &device_snap(&v, "listening", 0)),
        Some(Event::Start)
    );
    assert_eq!(r.step(2_000, &device_snap(&v, "listening", 9)), None);
    assert_eq!(
        r.step(3_000, &device_snap(&v, "connected", 9)),
        Some(Event::Change)
    );
    let beat = 3_000 + BEAT_MS;
    assert_eq!(r.step(beat - 1, &device_snap(&v, "connected", 50)), None);
    assert_eq!(
        r.step(beat, &device_snap(&v, "connected", 50)),
        Some(Event::Beat)
    );
    // A state that is no longer reported is a change too.
    let mut less = Snapshot::new();
    less.set(&v, "sensor.state", sym("none")).unwrap();
    assert_eq!(r.step(beat + 1_000, &less), Some(Event::Change));
}

#[test]
fn device_row_text_matches_the_host_reader() {
    let v = Vocab::parse(DEVICE_FACTS).unwrap();
    // tests/python/test_device_model.py parses the same line.
    assert_eq!(
        world_device::format_row(
            3000,
            world_device::Event::Change,
            &device_snap(&v, "connected", 9)
        ),
        "D1 ms=3000 ev=change | peer(ieee11073).received=9 peer(ieee11073).state=connected sensor.state=none"
    );
}

#[test]
fn device_vocabulary_holds_no_free_text() {
    let v = Vocab::parse(DEVICE_FACTS).unwrap();
    assert!(v.defs.iter().all(|d| !matches!(d.ty, FactType::Text)));
}
