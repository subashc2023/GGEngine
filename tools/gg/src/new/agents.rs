//! The skills, subagents and MCP settings shared by the engine and standalone games.
//!
//! Each client reads the instructions in `.agents`. The other directories hold only discovery
//! metadata and paths, so edits reach every client even on checkouts without symlinks.

use super::toml_string;

macro_rules! source {
    ($path:literal) => {
        ($path, include_str!(concat!("../../../../", $path)))
    };
}

/// Only the game's `gg` belongs in its settings. The checkout can have other servers and
/// personal settings in the same files.
pub(super) fn files() -> Vec<(String, String)> {
    let mut files = entries();
    let server = serde_json::json!({"mcpServers": {"gg": {"command": "gg", "args": ["mcp"]}}});
    let json =
        |value: &serde_json::Value| serde_json::to_string_pretty(value).expect("JSON value") + "\n";
    files.extend(
        PAGES
            .iter()
            .map(|&(path, text)| (path.to_owned(), text.to_owned())),
    );
    for path in [".mcp.json", ".agents/mcp_config.json"] {
        files.push((path.to_owned(), json(&server)));
    }
    let mut pi = server;
    pi["mcpServers"]["gg"]["cwd"] = ".".into();
    pi["mcpServers"]["gg"]["description"] =
        "The gg tool API on a game running under `gg run`: status, logs, captures, pixels, entities, scenes, art".into();
    files.push((".pi/mcp.json".to_owned(), json(&pi)));
    files.push((
        ".codex/config.toml".to_owned(),
        "[mcp_servers.gg]\ncommand = \"gg\"\nargs = [\"mcp\"]\n".to_owned(),
    ));
    files
}

/// The pages that skills link to, which their readers open as they need them.
const PAGES: &[(&str, &str)] = &[
    source!(".agents/skills/gg-art/styles/onebit.md"),
    source!(".agents/skills/gg-art/styles/tiny.md"),
    source!(".agents/skills/gg-art/styles/flat.md"),
    source!(".agents/skills/gg-art/styles/toys.md"),
    source!(".agents/skills/gg-art/styles/people.md"),
    source!(".agents/skills/gg-art/styles/hd2d.md"),
    source!(".agents/skills/gg-art/styles/real.md"),
    source!(".agents/skills/gg-art/styles/labels.md"),
    source!(".agents/skills/gg-model/bodies.md"),
    source!(".agents/skills/gg-model/motion.md"),
];

fn entries() -> Vec<(String, String)> {
    let mut files = Vec::new();
    for (path, text) in [
        source!(".agents/skills/gg-live/SKILL.md"),
        source!(".agents/skills/gg-debug/SKILL.md"),
        source!(".agents/skills/gg-sound/SKILL.md"),
        source!(".agents/skills/gg-art/SKILL.md"),
        source!(".agents/skills/gg-model/SKILL.md"),
        source!(".agents/skills/gg-pixel/SKILL.md"),
    ] {
        let (header, _) = text.split_once("\n---\n").expect("skill frontmatter");
        files.push((path.to_owned(), text.to_owned()));
        files.push((
            path.replacen(".agents/", ".claude/", 1),
            format!("{header}\n---\n\nRead and follow `{path}` from the project root.\n"),
        ));
    }

    // Claude Code and Pi spell the engine's MCP tools alike. Pi reaches them through codemode.
    for ((path, text), claude, pi, mcp) in [
        (
            source!(".agents/agents/gg-looker.md"),
            "Read, Bash, Glob, Grep",
            "read, bash, find, grep, codemode",
            "help status sessions logs capture frames images pixel pick cast world_to_screen \
             viewport overlays entities entity get cells ui pause resume step",
        ),
        (
            source!(".agents/agents/gg-artist.md"),
            "Read, Write, Edit, Bash, Glob, Grep",
            "read, write, edit, bash, find, grep, codemode",
            "help art",
        ),
        // It calls `gg` in a shell, since each MCP tool listed here adds its schema to the context
        // the subagent starts with.
        (
            source!(".agents/agents/gg-worker.md"),
            "Read, Write, Edit, Bash, Glob, Grep",
            "read, write, edit, bash, find, grep",
            "",
        ),
    ] {
        let (header, _) = text.split_once("\n---\n").expect("subagent frontmatter");
        let field = |key| {
            header
                .lines()
                .find_map(|line| line.strip_prefix(key))
                .expect("subagent field")
        };
        let name = path
            .trim_start_matches(".agents/agents/")
            .trim_end_matches(".md");
        assert_eq!(name, field("name: "), "the file names its subagent");
        let description = field("description: ");
        let prompt = format!(
            "Read `{path}` from the project root and follow the instructions below its YAML header."
        );
        files.push((path.to_owned(), text.to_owned()));
        let mut tools = String::new();
        for tool in mcp.split_whitespace() {
            tools.push_str(", mcp__gg__");
            tools.push_str(tool);
        }
        for (client, native) in [("claude", claude), ("pi", pi)] {
            files.push((
                format!(".{client}/agents/{name}.md"),
                format!(
                    "---\nname: {name}\ndescription: {description}\n\
                     tools: {native}{tools}\n---\n\n{prompt}\n"
                ),
            ));
        }
        files.push((
            format!(".codex/agents/{name}.toml"),
            format!(
                "name = {}\ndescription = {}\ndeveloper_instructions = {}\n",
                toml_string(name),
                toml_string(description),
                toml_string(&prompt),
            ),
        ));
    }
    files
}

/// The same links work from either project root.
pub(super) fn workflows() -> &'static str {
    let (_, section) = include_str!("../../../../AGENTS.md")
        .split_once("### Running games, debugging, sound and art\n")
        .expect("the agent workflows");
    section
        .split_once("\n##")
        .expect("the following section")
        .0
        .trim()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents_md::root;
    use std::fs;

    #[test]
    fn agent_entries_match_the_shared_instructions() {
        let update = std::env::var("GG_UPDATE_REFERENCES").as_deref() == Ok("1");
        let entries = entries();
        for path in crate::agents_md::links(workflows())
            .iter()
            .filter(|s| s.ends_with(".md"))
        {
            assert!(
                entries.iter().any(|(file, _)| file == *path),
                "gg new misses {path}"
            );
        }
        for (path, text) in entries {
            let file = root().join(&path);
            if path.starts_with(".agents/") {
                assert!(workflows().contains(&path), "{path} missing from AGENTS.md");
                let description = text
                    .lines()
                    .find_map(|line| line.strip_prefix("description: "))
                    .expect("a description");
                // An unquoted YAML description can't contain a colon followed by a space.
                assert!(
                    description.starts_with('"') || !description.contains(": "),
                    "{path}"
                );
            } else if update {
                fs::create_dir_all(file.parent().expect("a directory")).expect("directory created");
                fs::write(&file, &text).expect("entry written");
            }
            assert_eq!(fs::read_to_string(&file).expect("an entry"), text, "{path}");
        }
    }

    /// A game gets every page its skills link to.
    #[test]
    fn skills_pages_come_with_them() {
        let game = files();
        for (path, text) in &game {
            let Some(folder) = path.strip_suffix("SKILL.md") else {
                continue;
            };
            for link in text
                .split("](")
                .skip(1)
                .filter_map(|rest| rest.split(')').next())
            {
                if link.ends_with(".md") && !link.starts_with("..") && !path.starts_with(".claude")
                {
                    let page = format!("{folder}{link}");
                    assert!(
                        game.iter().any(|(file, _)| *file == page),
                        "gg new misses {page}"
                    );
                }
            }
        }
    }

    #[test]
    fn all_clients_launch_the_local_gg_in_the_engine_and_the_installed_gg_in_a_game() {
        let game = files();
        for path in [
            ".mcp.json",
            ".pi/mcp.json",
            ".agents/mcp_config.json",
            ".codex/config.toml",
        ] {
            let engine = fs::read_to_string(root().join(path)).expect("engine config");
            let (_, installed) = game
                .iter()
                .find(|(file, _)| file == path)
                .expect("game config");
            for (text, command) in [(&engine, "target/debug/gg"), (installed, "gg")] {
                if path.ends_with(".toml") {
                    let config: toml_edit::DocumentMut = text.parse().expect("Codex config");
                    let server = &config["mcp_servers"]["gg"];
                    assert_eq!(server["command"].as_str(), Some(command));
                    let args = server["args"].as_array().expect("arguments");
                    assert_eq!(args.len(), 1);
                    assert_eq!(args.get(0).and_then(toml_edit::Value::as_str), Some("mcp"));
                } else {
                    let config: serde_json::Value = serde_json::from_str(text).expect("MCP config");
                    let server = &config["mcpServers"]["gg"];
                    assert_eq!(server["command"], command);
                    assert_eq!(server["args"], serde_json::json!(["mcp"]));
                }
            }
        }
    }
}
