//! The four Slack verbs of the wire, answered for the operator app only.
//!
//! The trust check is here and nowhere else gets to skip it: any peer that is
//! not [`PeerTrust::OperatorApp`], or whose frame fails the connection's
//! `operator_nonce` and the answer-time peer re-check, is answered `slack_result { ok: false,
//! reason: not_operator_app }` and the Slack service is never called. (A
//! network peer never gets this far: `refuse_for_network` answers it first.)
//! Nothing here logs; a `slack_sign_in` frame's tokens are secrets and its
//! `Debug` is redacted.

use tokio::sync::mpsc::UnboundedSender;

use crate::data::slack::service::{slack_service, ConversationRead, SlackOutcome};
use crate::data::slack::wire::{SlackOp, SlackRefusal, SlackStateBody};
use crate::ipc::peer::PeerTrust;
use crate::ipc::protocol::{ClientMsg, ServerMsg};

/// Is `msg` one of the Slack verbs?
pub fn is_slack_verb(msg: &ClientMsg) -> bool {
    matches!(
        msg,
        ClientMsg::SlackConversationRequest { .. }
            | ClientMsg::SlackMarkRead { .. }
            | ClientMsg::SlackSignIn { .. }
            | ClientMsg::SlackSignOut { .. }
    )
}

/// The `slack_state` frame for a body.
pub fn state_frame(body: SlackStateBody) -> ServerMsg {
    ServerMsg::SlackState {
        status: body.status,
        workspace: body.workspace,
        me: body.me,
        elsewhere_host: body.elsewhere_host,
        mark_read_available: body.mark_read_available,
        conversations: body.conversations,
    }
}

fn result(request_id: String, op: SlackOp, outcome: SlackOutcome) -> ServerMsg {
    ServerMsg::SlackResult {
        request_id,
        op,
        ok: outcome.is_ok(),
        reason: outcome.reason,
        scopes: outcome.scopes,
    }
}

/// Answer a Slack verb on `reply`. Spawns: sign-in and sign-out wait on Slack
/// and the Keychain.
pub fn handle(
    msg: ClientMsg,
    trust: PeerTrust,
    answer_check: Option<Result<(), String>>,
    reply: UnboundedSender<ServerMsg>,
) {
    let (request_id, op) = match &msg {
        ClientMsg::SlackConversationRequest { request_id, .. } => {
            (request_id.clone(), SlackOp::Conversation)
        }
        ClientMsg::SlackMarkRead { request_id, .. } => (request_id.clone(), SlackOp::MarkRead),
        ClientMsg::SlackSignIn { request_id, .. } => (request_id.clone(), SlackOp::SignIn),
        ClientMsg::SlackSignOut { request_id, .. } => (request_id.clone(), SlackOp::SignOut),
        _ => return,
    };
    // Who connected (`trust`, decided at `Hello`) and who is sending now (the
    // connection's nonce, then a fresh look at the peer): both, or refused.
    if trust != PeerTrust::OperatorApp || !matches!(answer_check, Some(Ok(()))) {
        let _ = reply.send(result(
            request_id,
            op,
            SlackOutcome::refused(SlackRefusal::NotOperatorApp),
        ));
        return;
    }
    let Some(service) = slack_service() else {
        let _ = reply.send(result(
            request_id,
            op,
            SlackOutcome::refused(SlackRefusal::UnsupportedHost),
        ));
        return;
    };
    tokio::spawn(async move {
        let frame = match msg {
            ClientMsg::SlackSignIn {
                request_id,
                user_token,
                app_token,
                ..
            } => result(request_id, op, service.sign_in(user_token, app_token).await),
            ClientMsg::SlackSignOut { request_id, .. } => {
                result(request_id, op, service.sign_out().await)
            }
            ClientMsg::SlackMarkRead {
                request_id,
                conversation,
                thread_ts,
                up_to_ts,
                ..
            } => result(
                request_id,
                op,
                service.mark_read(conversation, thread_ts, up_to_ts).await,
            ),
            ClientMsg::SlackConversationRequest {
                request_id,
                conversation,
                thread_ts,
                before,
                limit,
                ..
            } => {
                let read = service
                    .read_conversation(
                        &conversation,
                        thread_ts.as_deref(),
                        before.as_deref(),
                        limit as usize,
                    )
                    .await;
                match read {
                    ConversationRead::Messages {
                        messages,
                        has_more,
                        newest_shown,
                    } => ServerMsg::SlackConversation {
                        request_id,
                        conversation,
                        thread_ts,
                        messages,
                        has_more,
                        newest_shown_ts: newest_shown,
                    },
                    ConversationRead::Refused(reason) => {
                        result(request_id, op, SlackOutcome::refused(reason))
                    }
                }
            }
            _ => return,
        };
        let _ = reply.send(frame);
    });
}
