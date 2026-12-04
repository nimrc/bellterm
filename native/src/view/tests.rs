use super::*;
use serde_json::{Value, json};

const SNAPSHOT: &str =
    include_str!("../../../crates/herdr-protocol/tests/fixtures/endpoint-snapshot-v1.json");

#[test]
fn the_view_names_the_supported_methods_and_each_workspace_repository() {
    let mut snapshot: ClientShellSnapshot = serde_json::from_str(SNAPSHOT).unwrap();
    let methods = ["pane.swap", "worktree.list"];
    let view: Value = serde_json::to_value(ShellView::new(&snapshot, &methods)).unwrap();
    assert_eq!(view["methods"], json!(["pane.swap", "worktree.list"]));
    let workspace = &view["workspaces"][0];
    assert_eq!(workspace["repo_key"], "repo/main");
    assert_eq!(workspace["worktree"], "main");
    assert_eq!(workspace["linked_worktree"], true);

    snapshot.workspaces[0].worktree = None;
    let view: Value = serde_json::to_value(ShellView::new(&snapshot, &[])).unwrap();
    assert_eq!(view["methods"], json!([]));
    assert!(view["workspaces"][0]["repo_key"].is_null());
    assert_eq!(view["workspaces"][0]["linked_worktree"], false);
}
