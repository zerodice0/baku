//! The CLI and MCP catalog list each daemon and MCP client error code once,
//! with a meaning, a fix and the retryability scripts branch on.

use ba_mcp::client::{CODE_CONNECTION_ERROR, CODE_DAEMON_ERROR, CODE_PROTOCOL_ERROR, CODE_TIMEOUT};
use ba_mcp::compact::{CliExec, TOOL_GUIDE, call};
use ba_protocol::ErrorCode;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::Arc;

/// Fails to compile when a variant is added, so [`ErrorCode::ALL`] stays complete.
fn listed_in_all(code: ErrorCode) -> bool {
    match code {
        ErrorCode::AuthError
        | ErrorCode::ParseError
        | ErrorCode::UnknownCommand
        | ErrorCode::ValidationError
        | ErrorCode::NotFound
        | ErrorCode::InvalidState
        | ErrorCode::DriverUnsafe
        | ErrorCode::BlenderError
        | ErrorCode::JobCancelled
        | ErrorCode::SessionStopping
        | ErrorCode::SessionCapacity
        | ErrorCode::Timeout
        | ErrorCode::ScriptError
        | ErrorCode::InternalError => ErrorCode::ALL.contains(&code),
    }
}

#[test]
fn error_catalog_lists_every_error_code() {
    let catalog = ba_mcp::result::error_catalog();
    let entries = catalog["errors"].as_array().unwrap();
    let listed: Vec<&str> = entries
        .iter()
        .map(|entry| entry["code"].as_str().unwrap())
        .collect();
    let unique: BTreeSet<&str> = listed.iter().copied().collect();
    assert_eq!(unique.len(), listed.len(), "each code once: {listed:?}");

    let mut expected: BTreeSet<&str> = ErrorCode::ALL
        .iter()
        .inspect(|code| assert!(listed_in_all(**code)))
        .map(|code| code.as_str())
        .collect();
    expected.extend([
        CODE_CONNECTION_ERROR,
        CODE_TIMEOUT,
        CODE_DAEMON_ERROR,
        CODE_PROTOCOL_ERROR,
        "SERVER_BUSY",
        "SESSION_RESTORE_FAILED",
        "OUTCOME_UNKNOWN",
        ba_mcp::result::CODE_REPLY_TOO_LARGE,
    ]);
    assert_eq!(unique, expected);
    for entry in entries {
        let code = entry["code"].as_str().unwrap();
        for key in ["meaning", "fix"] {
            assert!(
                entry[key]
                    .as_str()
                    .is_some_and(|text| !text.trim().is_empty()),
                "{code}: {key}"
            );
        }
        assert_eq!(
            entry["retryable"],
            ba_mcp::result::retryable(code),
            "{code}: retryable"
        );
    }

    let capacity = entries
        .iter()
        .find(|entry| entry["code"] == "SESSION_CAPACITY")
        .expect("SESSION_CAPACITY is catalogued");
    assert_eq!(capacity["retryable"], true);
}

#[test]
fn compact_guide_lists_error_codes_without_running_cli() {
    let expected = ba_mcp::result::error_catalog();
    let exec: CliExec = Arc::new(|_, _, _| panic!("error discovery must not run the CLI"));
    for args in [json!({"errors": true}), json!({"topic": "errors"})] {
        let reply = call(TOOL_GUIDE, Some(&args), &exec, None, None);
        assert_eq!(reply["isError"], false, "{reply}");
        let catalog: Value = serde_json::from_str(reply["content"][0]["text"].as_str().unwrap())
            .expect("guide catalog is JSON");
        assert_eq!(catalog, expected);
    }
}
