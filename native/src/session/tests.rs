use super::*;
use serde_json::Value;

fn json(event: UiEvent) -> Value {
    serde_json::from_str(&event.to_json()).unwrap()
}

#[test]
fn an_outdated_host_install_refused_by_the_bridge_is_a_version_mismatch() {
    let error = Error::Client(herdr_client::Error::BridgeIncompatible {
        generation: None,
        version: Some("0.8.0".into()),
    });
    assert_eq!(
        connector_mismatch(&error),
        Some(VersionMismatch::DaemonOutdated {
            server_version: Some("0.8.0".into())
        })
    );
}

#[test]
fn other_connector_failures_are_not_version_mismatches() {
    assert_eq!(connector_mismatch(&Error::Timeout), None);
    assert_eq!(
        connector_mismatch(&Error::Client(herdr_client::Error::SshTimeout)),
        None
    );
}

#[test]
fn version_mismatches_name_the_side_to_update() {
    let daemon = json(
        VersionMismatch::DaemonOutdated {
            server_version: Some("0.8.0".into()),
        }
        .into(),
    );
    assert_eq!(daemon["type"], "version_mismatch");
    assert_eq!(daemon["outdated"], "daemon");
    assert_eq!(daemon["server_version"], "0.8.0");
    assert_eq!(daemon["min_version"], MIN_HERDR_VERSION);

    let app = json(
        VersionMismatch::ClientOutdated {
            server_version: None,
        }
        .into(),
    );
    assert_eq!(app["outdated"], "app");
    assert!(app["server_version"].is_null());
}

#[test]
fn a_rejected_sign_in_names_the_hop_to_retry() {
    let error = Error::AuthRejected {
        hop: 1,
        host: "box:22".into(),
    };
    let event = json(connector_refusal(&error).unwrap());
    assert_eq!(event["type"], "auth_rejected");
    assert_eq!(event["hop"], 1);
    assert_eq!(event["host"], "box:22");
}

#[test]
fn an_untrusted_host_key_is_a_refusal_and_a_timeout_is_not() {
    let untrusted = Error::UntrustedHostKey {
        hop: 0,
        host: "box:22".into(),
        fingerprint: "SHA256:x".into(),
        changed: false,
    };
    assert_eq!(
        json(connector_refusal(&untrusted).unwrap())["type"],
        "host_key"
    );
    assert!(connector_refusal(&Error::Timeout).is_none());
}

#[test]
fn a_bridge_closed_before_any_herdr_answered_offers_an_install() {
    let error = Error::Client(herdr_client::Error::SshClosed);
    let event = connector_refusal(&error).unwrap();
    assert_eq!(event, UiEvent::HerdrMissing);
    assert_eq!(json(event)["type"], "herdr_missing");
    assert_eq!(connector_refusal(&Error::SshClosed), None);
}

#[test]
fn a_windows_host_without_herdr_offers_an_install() {
    let error = Error::Client(herdr_client::Error::SshRefused(
        herdr_client::SshFailure::HerdrMissing,
    ));
    assert_eq!(connector_refusal(&error), Some(UiEvent::HerdrMissing));
}

#[test]
fn ui_methods_parse_by_their_wire_names() {
    for method in UI_METHODS {
        assert_eq!(parse_method(method.as_str()).unwrap(), *method);
    }
    for name in [
        "layout.set_split_ratio",
        "pane.copy_search",
        "pane.focus_direction",
        "pane.link.activate",
        "pane.link.resolve",
        "pane.swap",
        "tab.move",
        "workspace.move",
        "worktree.create",
        "worktree.list",
        "worktree.open",
        "worktree.remove",
    ] {
        assert_eq!(parse_method(name).unwrap().as_str(), name);
    }
}

#[test]
fn methods_the_ui_has_no_use_for_are_refused() {
    // Known to herdr-client, known only to the daemon, and known to neither.
    for name in ["command.invoke", "workspace.move_block", "server.stop", ""] {
        assert!(
            matches!(parse_method(name), Err(Error::UnknownMethod(refused)) if refused == name)
        );
    }
}

#[test]
fn only_ui_methods_the_daemon_advertises_are_supported() {
    let advertised =
        ["worktree.list", "command.invoke", "pane.read", "pane.swap"].map(String::from);
    assert_eq!(
        supported_methods(&advertised),
        ["pane.swap", "worktree.list"]
    );
    assert!(supported_methods(&[]).is_empty());
}

fn code_prompt() -> Prompt {
    Prompt {
        hop: 1,
        host: "box:22".into(),
        name: String::new(),
        instructions: "Open your authenticator".into(),
        text: "Verification code:".into(),
        echo: false,
    }
}

#[test]
fn a_hosts_question_reaches_the_ui_and_takes_one_answer() {
    let (events, received) = bounded(4);
    let shared = Shared::new(events);
    let (answer, mut answered) = tokio::sync::oneshot::channel();
    shared.ask(code_prompt(), answer);
    assert_eq!(
        json(received.try_recv().unwrap()),
        json!({
            "type": "auth_prompt", "id": 1, "hop": 1, "host": "box:22", "name": "",
            "instructions": "Open your authenticator", "prompt": "Verification code:",
            "echo": false,
        })
    );
    // An answer meant for another question leaves this one waiting.
    assert!(matches!(
        shared.settle_prompt(2, None),
        Err(Error::NoPrompt)
    ));
    let code = Zeroizing::new("123456".to_owned());
    shared.settle_prompt(1, Some(code.clone())).unwrap();
    assert_eq!(answered.try_recv().unwrap(), Some(code));
    assert!(matches!(
        shared.settle_prompt(1, None),
        Err(Error::NoPrompt)
    ));
}

#[test]
fn a_question_is_declined_by_the_ui_or_when_no_ui_is_left_to_hear_it() {
    let (events, received) = bounded(4);
    let shared = Shared::new(events);
    let (answer, mut answered) = tokio::sync::oneshot::channel();
    shared.ask(code_prompt(), answer);
    shared.settle_prompt(1, None).unwrap();
    assert_eq!(answered.try_recv().unwrap(), None);

    // Once sign-in stopped waiting, as after its timeout, an answer is late.
    let (answer, answered) = tokio::sync::oneshot::channel();
    shared.ask(code_prompt(), answer);
    drop(answered);
    assert!(matches!(
        shared.settle_prompt(2, Some(Zeroizing::default())),
        Err(Error::NoPrompt)
    ));

    drop(received);
    let (answer, mut answered) = tokio::sync::oneshot::channel();
    shared.ask(code_prompt(), answer);
    assert!(answered.try_recv().is_err());
    assert!(matches!(
        shared.settle_prompt(3, None),
        Err(Error::NoPrompt)
    ));
}
