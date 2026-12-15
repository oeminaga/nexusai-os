//! Multi-agent environment blueprints stored under `/etc/agentic/genesis/<env>/`.

extern crate alloc;
use alloc::string::String;

pub const GENESIS_DIR: &str = "/etc/agentic/genesis";
pub const BLUEPRINT_NAME_MAX: usize = 64;
pub const ENV_NAME_MAX: usize = 64;

pub struct BlueprintSpec<'a> {
    pub name: &'a str,
    pub role: &'a str,
    pub system_prompt: &'a str,
    pub skills: &'a str,
    pub model_hint: &'a str,
    pub tools: &'a str,
}

fn validate_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.contains('/')
        && !s.contains('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn env_dir(env_name: &str) -> String {
    let mut p = String::from(GENESIS_DIR);
    p.push('/');
    p.push_str(env_name);
    p
}

fn env_conf_path(env_name: &str) -> String {
    let mut p = env_dir(env_name);
    p.push_str("/env.conf");
    p
}

fn agent_conf_path(env_name: &str, agent_name: &str) -> String {
    let mut p = env_dir(env_name);
    p.push('/');
    p.push_str(agent_name);
    p.push_str(".conf");
    p
}

// Parse a key=value line, returning the value if key matches
fn parse_conf_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let line = line.trim();
    if line.starts_with(key) && line[key.len()..].starts_with('=') {
        Some(&line[key.len() + 1..])
    } else {
        None
    }
}

pub fn env_create(env_name: &str, description: &str) -> Result<(), &'static str> {
    if !validate_identifier(env_name) {
        return Err("invalid-name");
    }
    let dir = env_dir(env_name);
    let _ = crate::kernel::fs::create_dir_path(GENESIS_DIR);
    let _ = crate::kernel::fs::create_dir_path(&dir);
    // Read existing agents list if env.conf already exists
    let mut existing_agents = String::new();
    let conf_path = env_conf_path(env_name);
    let mut buf = [0u8; 512];
    if let Ok(n) = crate::kernel::fs::read_file_path(&conf_path, &mut buf) {
        let text = core::str::from_utf8(&buf[..n]).unwrap_or("");
        for line in text.lines() {
            if let Some(v) = parse_conf_field(line, "agents") {
                existing_agents = String::from(v);
                break;
            }
        }
    }
    let mut conf = String::new();
    conf.push_str("name=");
    conf.push_str(env_name);
    conf.push('\n');
    conf.push_str("desc=");
    conf.push_str(description);
    conf.push('\n');
    conf.push_str("agents=");
    conf.push_str(&existing_agents);
    conf.push('\n');
    crate::kernel::fs::upsert_file_path(&conf_path, conf.as_bytes()).map_err(|_| "fs-error")?;
    Ok(())
}

pub fn env_add_blueprint(env_name: &str, spec: &BlueprintSpec) -> Result<(), &'static str> {
    if !validate_identifier(env_name) {
        return Err("invalid-env");
    }
    if !validate_identifier(spec.name) {
        return Err("invalid-agent");
    }
    // Write agent conf
    let mut conf = String::new();
    conf.push_str("role=");
    conf.push_str(spec.role);
    conf.push('\n');
    conf.push_str("prompt=");
    conf.push_str(spec.system_prompt);
    conf.push('\n');
    conf.push_str("skills=");
    conf.push_str(spec.skills);
    conf.push('\n');
    conf.push_str("model=");
    conf.push_str(spec.model_hint);
    conf.push('\n');
    conf.push_str("tools=");
    conf.push_str(spec.tools);
    conf.push('\n');
    let agent_path = agent_conf_path(env_name, spec.name);
    crate::kernel::fs::upsert_file_path(&agent_path, conf.as_bytes()).map_err(|_| "fs-error")?;
    // Update env.conf agents list
    let conf_path = env_conf_path(env_name);
    let mut buf = [0u8; 2048];
    let mut name_val = String::new();
    let mut desc_val = String::new();
    let mut agents_val = String::new();
    if let Ok(n) = crate::kernel::fs::read_file_path(&conf_path, &mut buf) {
        let text = core::str::from_utf8(&buf[..n]).unwrap_or("");
        for line in text.lines() {
            if let Some(v) = parse_conf_field(line, "name") {
                name_val = String::from(v);
            } else if let Some(v) = parse_conf_field(line, "desc") {
                desc_val = String::from(v);
            } else if let Some(v) = parse_conf_field(line, "agents") {
                agents_val = String::from(v);
            }
        }
    }
    // Add agent name if not already present
    let already_listed = agents_val.split(',').any(|a| a.trim() == spec.name);
    if !already_listed {
        if !agents_val.is_empty() {
            agents_val.push(',');
        }
        agents_val.push_str(spec.name);
    }
    let mut new_conf = String::new();
    new_conf.push_str("name=");
    new_conf.push_str(&name_val);
    new_conf.push('\n');
    new_conf.push_str("desc=");
    new_conf.push_str(&desc_val);
    new_conf.push('\n');
    new_conf.push_str("agents=");
    new_conf.push_str(&agents_val);
    new_conf.push('\n');
    crate::kernel::fs::upsert_file_path(&conf_path, new_conf.as_bytes()).map_err(|_| "fs-error")?;
    Ok(())
}

pub fn env_list(out: &mut [u8]) -> Result<usize, &'static str> {
    let inode = crate::kernel::fs::resolve_path(GENESIS_DIR)
        .map_err(|_| "fs-error")?
        .ok_or("not-found")?;
    let mut entries = [crate::kernel::fs::DirListEntry::empty(); 32];
    let n = crate::kernel::fs::list_dir(inode, &mut entries).map_err(|_| "fs-error")?;
    let mut pos = 0usize;
    for entry in &entries[..n] {
        let name_len = entry.name_len as usize;
        let raw = &entry.name[..name_len];
        if raw.is_empty() {
            continue;
        }
        if pos + raw.len() + 1 > out.len() {
            break;
        }
        if pos > 0 {
            out[pos] = b'\n';
            pos += 1;
        }
        out[pos..pos + raw.len()].copy_from_slice(raw);
        pos += raw.len();
    }
    Ok(pos)
}

pub fn env_show(env_name: &str, out: &mut [u8]) -> Result<usize, &'static str> {
    if !validate_identifier(env_name) {
        return Err("invalid-name");
    }
    let conf_path = env_conf_path(env_name);
    let mut buf = [0u8; 512];
    let n = crate::kernel::fs::read_file_path(&conf_path, &mut buf).map_err(|_| "not-found")?;
    let text = core::str::from_utf8(&buf[..n]).unwrap_or("");
    let mut agents_val = "";
    let mut desc_val = "";
    for line in text.lines() {
        if let Some(v) = parse_conf_field(line, "agents") {
            agents_val = v;
        } else if let Some(v) = parse_conf_field(line, "desc") {
            desc_val = v;
        }
    }
    let mut result = String::new();
    result.push_str("env: ");
    result.push_str(env_name);
    result.push('\n');
    result.push_str("desc: ");
    result.push_str(desc_val);
    result.push('\n');
    for agent in agents_val.split(',') {
        let agent = agent.trim();
        if agent.is_empty() {
            continue;
        }
        let agent_path = agent_conf_path(env_name, agent);
        let mut abuf = [0u8; 1024];
        let mut role_val = "";
        let mut model_val = "";
        if let Ok(an) = crate::kernel::fs::read_file_path(&agent_path, &mut abuf) {
            let atext = core::str::from_utf8(&abuf[..an]).unwrap_or("");
            for line in atext.lines() {
                if let Some(v) = parse_conf_field(line, "role") {
                    role_val = v;
                } else if let Some(v) = parse_conf_field(line, "model") {
                    model_val = v;
                }
            }
        }
        result.push_str("agent: ");
        result.push_str(agent);
        result.push_str(" role=");
        result.push_str(role_val);
        result.push_str(" model=");
        result.push_str(model_val);
        result.push('\n');
    }
    let bytes = result.as_bytes();
    let to_copy = bytes.len().min(out.len());
    out[..to_copy].copy_from_slice(&bytes[..to_copy]);
    Ok(to_copy)
}

pub fn env_spawn(env_name: &str, task: &str, out: &mut [u8]) -> Result<usize, &'static str> {
    if !validate_identifier(env_name) {
        return Err("invalid-name");
    }
    let conf_path = env_conf_path(env_name);
    let mut buf = [0u8; 512];
    let n = crate::kernel::fs::read_file_path(&conf_path, &mut buf).map_err(|_| "not-found")?;
    let text = core::str::from_utf8(&buf[..n]).unwrap_or("");
    let mut agents_str = "";
    for line in text.lines() {
        if let Some(v) = parse_conf_field(line, "agents") {
            agents_str = v;
            break;
        }
    }
    let mut pos = 0usize;
    for agent_name in agents_str.split(',') {
        let agent_name = agent_name.trim();
        if agent_name.is_empty() {
            continue;
        }
        let agent_path = agent_conf_path(env_name, agent_name);
        let mut abuf = [0u8; 2048];
        let mut role_val = String::new();
        let mut prompt_val = String::new();
        let mut skills_val = String::new();
        if let Ok(an) = crate::kernel::fs::read_file_path(&agent_path, &mut abuf) {
            let atext = core::str::from_utf8(&abuf[..an]).unwrap_or("");
            for line in atext.lines() {
                if let Some(v) = parse_conf_field(line, "role") {
                    role_val = String::from(v);
                } else if let Some(v) = parse_conf_field(line, "prompt") {
                    prompt_val = String::from(v);
                } else if let Some(v) = parse_conf_field(line, "skills") {
                    skills_val = String::from(v);
                }
            }
        }
        // Build system prompt
        let mut system = String::new();
        system.push_str(&role_val);
        if !skills_val.is_empty() {
            let mut skill_buf = [0u8; 8192];
            if let Ok(sn) = crate::kernel::agent_skills::skill_inject(&skills_val, &mut skill_buf) {
                if sn > 0 {
                    system.push_str("\n\nSkills:\n");
                    if let Ok(s) = core::str::from_utf8(&skill_buf[..sn]) {
                        system.push_str(s);
                    }
                }
            }
        }
        system.push_str("\n\n");
        system.push_str(&prompt_val);
        // Call LLM
        let mut resp_buf = [0u8; 2048];
        let resp_n =
            crate::kernel::llm_remote::infer(&system, task, 1024, &mut resp_buf).unwrap_or(0);
        let resp_text = if resp_n > 0 {
            core::str::from_utf8(&resp_buf[..resp_n]).unwrap_or("[encoding-error]")
        } else {
            "[no llm configured]"
        };
        // Write "=== <agent_name> ===\n<response>\n"
        let header = alloc::format!("=== {agent_name} ===\n");
        let hb = header.as_bytes();
        if pos + hb.len() <= out.len() {
            out[pos..pos + hb.len()].copy_from_slice(hb);
            pos += hb.len();
        }
        let rb = resp_text.as_bytes();
        let to_copy = rb.len().min(out.len() - pos);
        out[pos..pos + to_copy].copy_from_slice(&rb[..to_copy]);
        pos += to_copy;
        if pos < out.len() {
            out[pos] = b'\n';
            pos += 1;
        }
    }
    Ok(pos)
}

pub fn env_remove(env_name: &str) -> Result<(), &'static str> {
    if !validate_identifier(env_name) {
        return Err("invalid-name");
    }
    // Clear env.conf
    let conf_path = env_conf_path(env_name);
    let _ = crate::kernel::fs::upsert_file_path(&conf_path, b"");
    Ok(())
}
