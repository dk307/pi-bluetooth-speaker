//! Wire-format guard: empty-struct command variants serialize byte-identically
//! to the older unit-variant form, so a newer schema client keeps talking to an
//! older camilladsp binary (and vice versa) during a rolling upgrade.

use camilladsp_schema::protocol::WsCommand;

#[test]
fn unit_style_commands_serialize_as_bare_tag() {
    assert_eq!(
        serde_json::to_string(&WsCommand::GetVersion {}).unwrap(),
        r#"{"command":"GetVersion"}"#
    );
    assert_eq!(
        serde_json::to_string(&WsCommand::GetState {}).unwrap(),
        r#"{"command":"GetState"}"#
    );
    assert_eq!(
        serde_json::to_string(&WsCommand::SubscribeState {}).unwrap(),
        r#"{"command":"SubscribeState"}"#
    );
    assert_eq!(
        serde_json::to_string(&WsCommand::StopSubscription {}).unwrap(),
        r#"{"command":"StopSubscription"}"#
    );
    assert_eq!(
        serde_json::to_string(&WsCommand::ResetClippedSamples {}).unwrap(),
        r#"{"command":"ResetClippedSamples"}"#
    );
    // Arg-carrying command shape is unchanged too.
    assert_eq!(
        serde_json::to_string(&WsCommand::SetConfigJson {
            value: "{}".to_string()
        })
        .unwrap(),
        r#"{"command":"SetConfigJson","value":"{}"}"#
    );
}
