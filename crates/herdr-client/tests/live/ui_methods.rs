//! The daemon contract behind the endpoint methods Bellterm's UI invokes for
//! worktrees, layout, scrollback search, and links: the parameters each takes
//! and the result or error code it answers.

use super::*;
use herdr_client::protocol::PaneSurfaceFrame;
use herdr_client::scrollback::{
    CopySearchParams, SearchDirection, TextPoint, TextRange, decode_copy_search,
};
use std::path::Path;

fn git(sandbox: &Sandbox, dir: &Path, args: &[&str]) {
    let status = sandbox
        .command("/usr/bin/git", "git.log")
        .current_dir(dir)
        .args(["-c", "user.name=live", "-c", "user.email=live@invalid"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

impl Session {
    fn boot(&self) -> String {
        self.snapshot.as_ref().unwrap().boot_id.clone()
    }

    /// The result of a request the daemon accepts.
    fn call(&mut self, method: Method, params: Value) -> Value {
        let id = self
            .client
            .handle
            .request(&self.boot(), method, params)
            .unwrap();
        let result = self.response(id);
        eprintln!("{method}: {result}");
        result
    }

    /// The error code of a request the daemon refuses.
    fn refusal(&mut self, method: Method, params: Value) -> String {
        let id = self
            .client
            .handle
            .request(&self.boot(), method, params)
            .unwrap();
        self.error_code(id)
    }
}

#[test]
#[ignore = "requires explicit HERDR_TEST_BINARY; spawns an isolated live daemon"]
fn worktree_methods_live() {
    let daemon = Daemon::start_with(|sandbox, _| {
        let repo = sandbox.dir.join("repo");
        fs::create_dir(&repo).unwrap();
        git(sandbox, &repo, &["init", "-q", "-b", "main"]);
        git(
            sandbox,
            &repo,
            &["commit", "-q", "--allow-empty", "-m", "x"],
        );
    });
    let repo = daemon.sandbox.dir.join("repo");
    let mut session = Session::open(&daemon);
    let outside = session
        .snapshot
        .as_ref()
        .unwrap()
        .focused_workspace_id
        .clone()
        .unwrap();

    // A path names the repository as well as a workspace inside it does.
    let listed = session.call(Method::WorktreeList, json!({"cwd": repo}));
    assert_eq!(listed["type"], "worktree_list");
    assert_eq!(listed["source"]["repo_name"], "repo");
    let repo_key = listed["source"]["repo_key"].as_str().unwrap().to_owned();
    assert_eq!(listed["worktrees"].as_array().unwrap().len(), 1);
    assert_eq!(listed["worktrees"][0]["branch"], "main");
    assert_eq!(listed["worktrees"][0]["is_linked_worktree"], false);
    assert!(listed["worktrees"][0]["open_workspace_id"].is_null());

    let main = session.call(
        Method::WorkspaceCreate,
        json!({"cwd": repo, "focus": false}),
    )["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let created = session.call(
        Method::WorktreeCreate,
        json!({"workspace_id": main, "branch": "feat", "focus": false}),
    );
    assert_eq!(created["type"], "worktree_created");
    assert_eq!(created["worktree"]["branch"], "feat");
    assert_eq!(created["worktree"]["is_linked_worktree"], true);
    assert_eq!(
        created["workspace"]["worktree"]["repo_key"],
        repo_key.as_str()
    );
    assert!(created["root_pane"]["pane_id"].is_string());
    assert!(created["tab"]["tab_id"].is_string());
    let linked = created["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(created["worktree"]["open_workspace_id"], linked.as_str());

    // The shell snapshot gives every checkout of the repository one key.
    let grouped = |snapshot: &ClientShellSnapshot| {
        let worktree = |id: &str| {
            let workspace = snapshot.workspaces.iter().find(|w| w.workspace_id == id)?;
            workspace.worktree.clone()
        };
        matches!((worktree(&main), worktree(&linked)), (Some(main), Some(linked))
            if main.key == repo_key && linked.key == repo_key
                && !main.is_linked_worktree && linked.is_linked_worktree)
    };
    if !grouped(session.snapshot.as_ref().unwrap()) {
        session.until(
            "both checkouts under one key",
            |event| matches!(event, ClientEvent::Snapshot(snapshot) if grouped(snapshot)),
        );
    }

    let listed = session.call(Method::WorktreeList, json!({"workspace_id": main}));
    assert_eq!(listed["source"]["source_workspace_id"], main.as_str());
    assert_eq!(listed["worktrees"][0]["open_workspace_id"], main.as_str());
    assert_eq!(listed["worktrees"][1]["open_workspace_id"], linked.as_str());

    let opened = session.call(
        Method::WorktreeOpen,
        json!({"workspace_id": main, "branch": "feat", "focus": false}),
    );
    assert_eq!(opened["type"], "worktree_opened");
    assert_eq!(opened["already_open"], true);
    assert_eq!(opened["workspace"]["workspace_id"], linked.as_str());

    let open = |branch: &str| json!({"workspace_id": main, "branch": branch});
    assert_eq!(
        session.refusal(Method::WorktreeOpen, open("absent")),
        "worktree_not_found"
    );
    assert_eq!(
        session.refusal(Method::WorktreeList, json!({"workspace_id": outside})),
        "not_git_worktree"
    );
    assert_eq!(
        session.refusal(Method::WorktreeRemove, json!({"workspace_id": main})),
        "not_linked_worktree"
    );
    let removed = session.call(Method::WorktreeRemove, json!({"workspace_id": linked}));
    assert_eq!(removed["type"], "worktree_removed");
    assert_eq!(removed["forced"], false);
    assert_eq!(removed["workspace_id"], linked.as_str());
    assert!(removed["path"].as_str().unwrap().ends_with("/repo/feat"));
    session.detach();
}

#[test]
#[ignore = "requires explicit HERDR_TEST_BINARY; spawns an isolated live daemon"]
fn layout_methods_live() {
    let daemon = Daemon::start();
    let mut session = Session::open(&daemon);
    let snapshot = session.snapshot.clone().unwrap();
    let workspace = snapshot.focused_workspace_id.clone().unwrap();
    let tab = snapshot.focused_tab_id.clone().unwrap();
    let left = snapshot.focused_pane_id.clone().unwrap();
    let right = session.call(
        Method::PaneSplit,
        json!({"target_pane_id": left, "direction": "right", "focus": true}),
    )["pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Without a pane the focused one moves; at the edge nothing changes.
    let moved = session.call(Method::PaneFocusDirection, json!({"direction": "left"}));
    assert_eq!(moved["type"], "pane_focus_direction");
    assert_eq!(moved["focus"]["changed"], true);
    assert_eq!(moved["focus"]["source_pane_id"], right.as_str());
    assert_eq!(moved["focus"]["focused_pane_id"], left.as_str());
    assert_eq!(
        moved["focus"]["layout"]["panes"][0]["pane_id"],
        left.as_str()
    );
    let edge = session.call(
        Method::PaneFocusDirection,
        json!({"direction": "left", "pane_id": left}),
    );
    assert_eq!(edge["focus"]["changed"], false);
    assert_eq!(edge["focus"]["reason"], "no_neighbor");
    assert_eq!(
        session.refusal(Method::PaneFocusDirection, json!({"direction": "back"})),
        "invalid_request"
    );

    // A swap names its neighbour by direction, or both panes outright.
    let swapped = session.call(
        Method::PaneSwap,
        json!({"pane_id": left, "direction": "right"}),
    );
    assert_eq!(swapped["type"], "pane_swap");
    assert_eq!(swapped["swap"]["changed"], true);
    assert_eq!(swapped["swap"]["target_pane_id"], right.as_str());
    assert_eq!(
        swapped["swap"]["layout"]["panes"][0]["pane_id"],
        right.as_str()
    );
    let back = session.call(
        Method::PaneSwap,
        json!({"source_pane_id": left, "target_pane_id": right}),
    );
    assert_eq!(back["swap"]["layout"]["panes"][0]["pane_id"], left.as_str());
    let edge = session.call(
        Method::PaneSwap,
        json!({"pane_id": left, "direction": "up"}),
    );
    assert_eq!(edge["swap"]["changed"], false);
    assert_eq!(edge["swap"]["reason"], "no_neighbor");

    // An empty path is the root split, and the daemon clamps the ratio.
    let ratio = |result: &Value| result["layout"]["root"]["ratio"].as_f64().unwrap();
    let set = session.call(
        Method::LayoutSetSplitRatio,
        json!({"tab_id": tab, "path": [], "ratio": 0.3}),
    );
    assert_eq!(set["type"], "layout_split_ratio_set");
    assert_eq!(set["layout"]["root"]["type"], "split");
    assert_eq!(set["layout"]["root"]["direction"], "right");
    assert_eq!(set["layout"]["root"]["first"]["pane_id"], left.as_str());
    assert!((ratio(&set) - 0.3).abs() < 1e-6);
    let clamped = session.call(
        Method::LayoutSetSplitRatio,
        json!({"pane_id": left, "path": [], "ratio": 5.0}),
    );
    assert!((ratio(&clamped) - 0.9).abs() < 1e-6);
    assert_eq!(
        session.refusal(
            Method::LayoutSetSplitRatio,
            json!({"tab_id": tab, "path": [true], "ratio": 0.5})
        ),
        "split_not_found"
    );

    let second_tab = session.call(
        Method::TabCreate,
        json!({"workspace_id": workspace, "focus": false}),
    )["tab"]["tab_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let tabs = session.call(
        Method::TabMove,
        json!({"tab_id": second_tab, "insert_index": 0}),
    );
    assert_eq!(tabs["type"], "tab_list");
    assert_eq!(tabs["tabs"][0]["tab_id"], second_tab.as_str());
    assert_eq!(tabs["tabs"][1]["tab_id"], tab.as_str());

    let second_workspace =
        session.call(Method::WorkspaceCreate, json!({"focus": false}))["workspace"]["workspace_id"]
            .as_str()
            .unwrap()
            .to_owned();
    let workspaces = session.call(
        Method::WorkspaceMove,
        json!({"workspace_id": second_workspace, "insert_index": 0}),
    );
    assert_eq!(workspaces["type"], "workspace_list");
    assert_eq!(
        workspaces["workspaces"][0]["workspace_id"],
        second_workspace.as_str()
    );
    assert_eq!(
        workspaces["workspaces"][1]["workspace_id"],
        workspace.as_str()
    );
    session.detach();
}

#[test]
#[ignore = "requires explicit HERDR_TEST_BINARY; spawns an isolated live daemon"]
fn search_and_link_methods_live() {
    let daemon = Daemon::start();
    let mut session = Session::open(&daemon);
    let boot = session.boot();
    let pane_id = session
        .snapshot
        .as_ref()
        .unwrap()
        .focused_pane_id
        .clone()
        .unwrap();

    // Enough output to scroll, a word the command line does not spell out,
    // then a bare URL and an OSC 8 hyperlink.
    let (plain, hyperlink) = (
        "https://example.invalid/plain",
        "https://example.invalid/osc8",
    );
    session
        .client
        .handle
        .send_input(
            &boot,
            &pane_id,
            vec![
                ClientPaneInputEvent::TextCommit(format!(
                    r"seq 1 40; printf '%s%s\n%s%s\n{plain}\n\033]8;;{hyperlink}\033\\LINKTEXT\033]8;;\033\\\n' NEE DLE NEE DLE"
                )),
                plugins::enter(),
            ],
        )
        .unwrap();
    // The pane's row holding the link text, once the prompt is back below it.
    let link_row = |surface: &PaneSurfaceFrame| {
        let rect = surface
            .panes
            .iter()
            .find(|p| p.pane_id == pane_id)?
            .inner_rect;
        let width = usize::from(surface.frame.width);
        let text = |row: u16| {
            surface.frame.cells[usize::from(rect.y + row) * width + usize::from(rect.x)..]
                [..usize::from(rect.width)]
                .iter()
                .map(|cell| cell.symbol.as_str())
                .collect::<String>()
        };
        (0..rect.height.saturating_sub(1))
            .find(|row| text(*row).trim() == "LINKTEXT" && text(row + 1).starts_with("LIVE>"))
    };
    let mut settled = None;
    session.until("the link text", |event| match event {
        ClientEvent::Surface(surface) if link_row(surface).is_some() => {
            settled = Some(surface.clone());
            true
        }
        _ => false,
    });
    let surface = settled.unwrap();
    let link_row = link_row(&surface).unwrap();
    let pane = surface.panes.iter().find(|p| p.pane_id == pane_id).unwrap();
    let scroll = pane.scroll.unwrap();
    assert!(scroll.max_offset_from_bottom > 0, "{scroll:?}");
    let revision = pane.content_revision;
    let at = |viewport_row: u16| {
        json!({
            "pane_id": pane_id, "viewport_row": viewport_row, "col": 2,
            "content_revision": revision,
            "offset_from_bottom": scroll.offset_from_bottom,
        })
    };

    // Regions are the cells to highlight, in viewport rows, columns inclusive.
    let resolved = session.call(Method::PaneLinkResolve, at(link_row - 1));
    assert_eq!(resolved["type"], "pane_link_resolved");
    assert_eq!(
        resolved["regions"],
        json!([{"row": link_row - 1, "start_col": 0, "end_col": plain.len() - 1}])
    );
    let activated = session.call(Method::PaneLinkActivate, at(link_row - 1));
    assert_eq!(activated["type"], "pane_link_activated");
    assert_eq!(activated["handled"], false);
    assert_eq!(activated["url"], plain);

    let resolved = session.call(Method::PaneLinkResolve, at(link_row));
    assert_eq!(resolved["type"], "pane_link_resolved");
    assert_eq!(
        session.call(Method::PaneLinkActivate, at(link_row))["url"],
        hyperlink
    );
    let nothing = session.call(Method::PaneLinkActivate, at(link_row + 1));
    assert_eq!(nothing["handled"], false);
    assert!(nothing["url"].is_null());
    let mut stale = at(link_row);
    stale["content_revision"] = 0.into();
    assert_eq!(
        session.refusal(Method::PaneLinkResolve, stale),
        "stale_content"
    );

    // Search rows count from the top of the scrollback, not the viewport.
    let mut params = CopySearchParams {
        pane_id: pane_id.clone(),
        query: "NEEDLE".into(),
        direction: SearchDirection::Backward,
        cursor: TextPoint::default(),
        content_revision: revision,
        previous: None,
    };
    let id = session.client.handle.copy_search(&boot, &params).unwrap();
    let found = decode_copy_search(&json!({"result": session.response(id)})).unwrap();
    assert_eq!(found.total, 2);
    assert_eq!(found.matches.len(), 2);
    // Backward from the top wraps to the last match; `end` is inclusive.
    assert_eq!(found.current_global, Some(1));
    let row = u32::try_from(scroll.max_offset_from_bottom).unwrap() + u32::from(link_row) - 2;
    assert_eq!(
        found.current_match(),
        Some(TextRange {
            start: TextPoint { row, col: 0 },
            end: TextPoint { row, col: 5 },
        })
    );
    params.previous = found.current_match();
    let id = session.client.handle.copy_search(&boot, &params).unwrap();
    let earlier = decode_copy_search(&json!({"result": session.response(id)})).unwrap();
    assert_eq!(earlier.current_global, Some(0));

    params.query = "no such text".into();
    let id = session.client.handle.copy_search(&boot, &params).unwrap();
    let none = session.response(id);
    assert_eq!(none["type"], "pane_copy_search");
    assert_eq!(none["total"], 0);
    assert_eq!(none["matches"], json!([]));
    assert!(none.get("current").is_none());
    params.content_revision = 0;
    let id = session.client.handle.copy_search(&boot, &params).unwrap();
    assert_eq!(session.error_code(id), "stale_content");
    session.detach();
}
