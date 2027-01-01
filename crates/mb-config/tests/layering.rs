//! Workspace layer check (plan 09, stage D).
//!
//! Parses every member's `[dependencies]` (not the dev ones) and asserts the
//! target layering, so a accidental edge fails the test suite in CI instead
//! of surfacing in an architecture review months later:
//!
//! * `mb-core` is a leaf: no workspace crates;
//! * `mb-config` is a leaf above `mb-core` only (its `Perplexica` /
//!   `ResearchGraph` definitions moved here in stage D — feature crates take
//!   them from `mb-config`, not the other way around);
//! * `mb-store` is a leaf: no workspace crates;
//! * `mb-strategy` computes signals and does not execute: it must not depend
//!   on `mb-execution` or `mb-broker` (the grid engine lives in
//!   `mb-execution::grid` now; `mb-broker` stays a dev-dependency for
//!   `MockBroker` in tests).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("workspace root resolves")
}

/// Workspace members as `(crate name, path relative to the root)`, read from
/// the root `Cargo.toml` `members` list.
fn members(root: &Path) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(root.join("Cargo.toml")).expect("root Cargo.toml");
    let start = text
        .find("members = [")
        .expect("root Cargo.toml declares members");
    let end = text[start..].find(']').expect("members list is closed");
    text[start..start + end]
        .split('"')
        // Between the quotes sit the member paths and the surrounding list
        // syntax (`members = [`, commas, newlines); only real members are
        // free of those characters.
        .filter(|part| !part.is_empty() && !part.contains(['[', ']', ',', '=']))
        .map(|part| {
            let path = part.trim().trim_end_matches('/').to_string();
            let name = path.rsplit('/').next().unwrap_or(&path).to_string();
            (name, path)
        })
        .collect()
}

/// Workspace-internal dependencies declared in `[dependencies]` of a member.
fn internal_dependencies(root: &Path, member: &str) -> Vec<String> {
    let manifest = root.join(member).join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest)
        .unwrap_or_else(|e| panic!("read {}: {e}", manifest.display()));
    let deps = text
        .find("\n[dependencies]\n")
        .expect("every member declares dependencies");
    let rest = &text[deps..];
    let section_end = rest[1..].find("\n[").map(|at| at + 1).unwrap_or(rest.len());
    rest[..section_end]
        .lines()
        .filter_map(|line| line.split('=').next())
        .map(|key| key.trim().to_string())
        .filter(|key| key.starts_with("mb-") || key == "llm-pipeline")
        .collect()
}

#[test]
fn workspace_layering_holds() {
    let root = workspace_root();
    let all = members(&root);
    assert!(
        all.len() >= 10,
        "the member list parse found the real workspace: {all:?}"
    );
    assert!(
        all.iter().any(|(name, _)| name == "mb-core"),
        "mb-core is a workspace member"
    );
    let graph: BTreeMap<String, Vec<String>> = all
        .iter()
        .map(|(name, path)| (name.clone(), internal_dependencies(&root, path)))
        .collect();

    for leaf in ["mb-core", "mb-store", "llm-pipeline", "mb-ml"] {
        let deps = graph
            .get(leaf)
            .unwrap_or_else(|| panic!("{leaf} is a workspace member"));
        assert!(
            deps.is_empty(),
            "{leaf} must be a leaf, found internal deps: {deps:?}"
        );
    }

    // mb-config sits directly on mb-core and nothing else (stage D moved the
    // Perplexica/ResearchGraph definitions into it for exactly this).
    assert_eq!(
        graph.get("mb-config").map(Vec::as_slice),
        Some(&["mb-core".to_string()][..]),
        "mb-config may depend only on mb-core"
    );

    // The strategy layer computes; it does not execute.
    let strategy = graph
        .get("mb-strategy")
        .expect("mb-strategy is a workspace member");
    for forbidden in ["mb-execution", "mb-broker"] {
        assert!(
            !strategy.contains(&forbidden.to_string()),
            "mb-strategy must not depend on {forbidden} (dev-dependencies are fine)"
        );
    }

    // The feature crates take their configs from the config leaf.
    assert!(
        graph
            .get("mb-mcp")
            .expect("mb-mcp is a workspace member")
            .contains(&"mb-config".to_string()),
        "mb-mcp takes PerplexicaConfig from mb-config"
    );
    assert!(
        graph
            .get("mb-research")
            .expect("mb-research is a workspace member")
            .contains(&"mb-config".to_string()),
        "mb-research takes ResearchGraphConfig from mb-config"
    );

    // No workspace crate may depend on the bot binary.
    for (member, deps) in &graph {
        assert!(
            !deps.iter().any(|d| d == "trader-bot"),
            "{member} depends on the trader-bot binary"
        );
    }
}
