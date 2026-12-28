use std::{collections::HashMap, future::Future, pin::Pin, sync::Arc};

use async_lsp::AnyNotification;

use crate::lsp::{process::LspProcess, traits::ServerAdapter};

/// A Volar-based Vue server (`vue-language-server` and friends): it
/// proxies tsserver commands as `tsserver/request` notifications and
/// blocks every query until a `tsserver/response` comes back. The
/// round-trips are forwarded to a `typescript-language-server` started
/// for the same root — the hybrid mode nvim-lspconfig's `vue_ls`
/// uses — and answered with the tsserver response's `body`. When no
/// peer is running, or the forward fails, the reply is null instead:
/// the server's documented "no project" fallback, which keeps it on
/// its tsconfig-less language service instead of deadlocking every
/// file it would have served.
pub struct Vue;

impl ServerAdapter for Vue {
    fn position_query_extensions(&self) -> Option<&'static [&'static str]> {
        // Never: this server registers no TypeScript semantic plugin,
        // so definition, reference, and hover answers for a `.vue`
        // file stand empty. Position queries go to
        // `typescript-language-server` (see its adapter); this server
        // only lists the file's symbols.
        Some(&[])
    }

    fn peer_servers(&self) -> &'static [&'static str] {
        &["typescript-language-server"]
    }

    fn notify<'a>(
        &'a self,
        notification: &'a AnyNotification,
        process: &'a LspProcess,
        peers: &'a HashMap<String, Arc<LspProcess>>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if notification.method != "tsserver/request" {
                return;
            }
            let Some(request) = tsserver_request(Some(&notification.params)) else {
                tracing::warn!("tsserver/request carries no usable id — not answering");
                return;
            };
            // The reply mirrors the request's wire shape: the two
            // clients of this protocol speak them as a pair, and
            // answering in the wrong one deadlocks the server.
            let reply = match forward(&request, peers).await {
                Some(body) => tsserver_response(&request.id, request.nested, &body),
                None => tsserver_response(&request.id, request.nested, &serde_json::Value::Null),
            };
            // A failing notify means the server is gone and there
            // is nothing left to answer; the client's responder
            // loop simply stops receiving.
            let _ = process.notify_tsserver_response(reply);
        })
    }
}

/// Forward one tsserver command to the `typescript-language-server`
/// peer, returning the tsserver response's `body` — the shape the Vue
/// server destructures. `None` when no peer runs, the command is not a
/// string, or the forward fails: the caller answers null instead.
async fn forward(
    request: &TsserverRequest,
    peers: &HashMap<String, Arc<LspProcess>>,
) -> Option<serde_json::Value> {
    let command = request.command.as_str()?;
    let peer = peers.get("typescript-language-server")?;
    match peer
        .execute_command(
            "typescript.tsserverRequest",
            serde_json::json!([command, request.args]),
        )
        .await
    {
        Ok(answer) => Some(
            answer
                .get("body")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        ),
        Err(err) => {
            tracing::warn!(
                "forwarding tsserver command '{command}' to typescript-language-server failed — answering null: {err}"
            );
            None
        }
    }
}

/// One `tsserver/request` notification, decoded: its reply id, the
/// wire shape it arrived in, and the tsserver command to forward.
#[derive(Debug, PartialEq)]
struct TsserverRequest {
    id: serde_json::Value,
    nested: bool,
    command: serde_json::Value,
    args: serde_json::Value,
}

/// The `tsserver/response` notification for `id`, carrying `body` in
/// the shape `nested` arrived in: `[[id, body]]` for the wrapped form
/// the real `@vue/language-server` speaks, `[id, body]` for the flat
/// form hand-rolled clients speak.
fn tsserver_response(
    id: &serde_json::Value,
    nested: bool,
    body: &serde_json::Value,
) -> serde_json::Value {
    if nested {
        serde_json::json!([[id, body]])
    } else {
        serde_json::json!([id, body])
    }
}

/// The tsserver command of a `tsserver/request` notification, and
/// whether its params rode nested — the shape the reply must mirror.
///
/// The two clients of this protocol speak their shapes as a pair. A
/// server driven by `vscode-languageserver-node` (the real
/// `@vue/language-server`) wraps the round-trip in an extra array: the
/// request's params are `[[id, command, args]]` — the library spreads a
/// notification's wire params as the handler's arguments — and the reply
/// it destructures is correspondingly `[[id, result]]`; a flat reply
/// reaches its handler as a bare number and crashes the destructuring,
/// leaving the server blocked forever. Hand-rolled clients (the fake
/// server in lsp-bridge's notification test, for one) speak the flat
/// `[id, command, args]` / `[id, result]` pair instead. Answering in
/// the shape the request arrived in works for both.
fn tsserver_request(params: Option<&serde_json::Value>) -> Option<TsserverRequest> {
    let first = params?.get(0)?;
    // Nested: `[[id, command, args]]` — the entry sits one level deeper.
    let entry = if first.is_array() { first } else { params? };
    let id = entry.get(0)?;
    if !id.is_number() {
        return None;
    }
    Some(TsserverRequest {
        id: id.clone(),
        nested: first.is_array(),
        command: entry.get(1)?.clone(),
        args: entry.get(2).cloned().unwrap_or(serde_json::Value::Null),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_queries_are_out_of_scope() {
        assert_eq!(Vue.position_query_extensions(), Some(&[] as &[&str]));
        assert_eq!(Vue.peer_servers(), &["typescript-language-server"]);
    }

    #[test]
    fn tsserver_request_recognizes_both_wire_shapes() {
        // The real @vue/language-server: params wrapped by its connection
        // library — `[[id, command, args]]`, answered `[[id, result]]`.
        let nested = tsserver_request(Some(&serde_json::json!(
            [[1, "_vue:projectInfo", {"file": "App.vue"}]]
        )))
        .expect("the nested shape parses");
        assert_eq!(nested.id, serde_json::json!(1));
        assert!(nested.nested);
        assert_eq!(nested.command, serde_json::json!("_vue:projectInfo"));
        assert_eq!(nested.args, serde_json::json!({"file": "App.vue"}));

        // A hand-rolled client's flat `[id, command, args]`.
        let flat = tsserver_request(Some(&serde_json::json!(
            [2, "_vue:projectInfo", {"file": "App.vue"}]
        )))
        .expect("the flat shape parses");
        assert_eq!(flat.id, serde_json::json!(2));
        assert!(!flat.nested);
        assert_eq!(flat.command, serde_json::json!("_vue:projectInfo"));
        assert_eq!(flat.args, serde_json::json!({"file": "App.vue"}));

        // Garbage carries no usable id: empty params, no params, a
        // non-numeric head — all skipped rather than answered wrong.
        assert_eq!(tsserver_request(None), None);
        assert_eq!(tsserver_request(Some(&serde_json::json!([]))), None);
        assert_eq!(
            tsserver_request(Some(&serde_json::json!(["no-id-here"]))),
            None
        );
    }

    #[test]
    fn tsserver_response_mirrors_the_request_shape() {
        assert_eq!(
            tsserver_response(
                &serde_json::json!(1),
                true,
                &serde_json::json!({"ok": true})
            ),
            serde_json::json!([[1, {"ok": true}]])
        );
        assert_eq!(
            tsserver_response(&serde_json::json!(2), false, &serde_json::Value::Null),
            serde_json::json!([2, null])
        );
    }
}
