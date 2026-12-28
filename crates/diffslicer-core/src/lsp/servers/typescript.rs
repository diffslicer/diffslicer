use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
};

use crate::{
    config::LspWarmup,
    lsp::{
        client::file_uri,
        process::LspProcess,
        traits::{ServerAdapter, ServerContext},
    },
};

/// A TypeScript language server (`typescript-language-server`): it
/// spawns tsserver and loads whatever tsserver plugins the
/// `initializationOptions` name. Loading `@vue/typescript-plugin` is
/// what makes `.vue` files answer definition, reference, and hover
/// queries — the Vue language server alone registers no TypeScript
/// semantic plugin, so those stand empty without it.
///
/// The plugin is found where a project keeps it: walking up from the
/// server's root in the checkout (the review tree carries no
/// `node_modules`), then from the review tree's own root, and last
/// from diffslicer's managed npm install — the `@vue/language-server`
/// auto-download brings `@vue/typescript-plugin` along as a
/// dependency, so a project without its own Vue tooling still gets
/// Vue definitions. No plugin found means no `initializationOptions`:
/// the server answers TypeScript as it always has.
pub struct TypeScript;

impl ServerAdapter for TypeScript {
    fn initialization_options(&self, cx: &ServerContext<'_>) -> Option<serde_json::Value> {
        let plugin = cx
            .root_in_checkout()
            .as_deref()
            .and_then(vue_plugin_from)
            .or_else(|| vue_plugin_from(cx.root))
            .or_else(managed_vue_plugin)?;
        Some(serde_json::json!({
            "plugins": [{
                "name": "@vue/typescript-plugin",
                "location": plugin,
                "languages": ["vue"],
            }],
        }))
    }

    fn wait_ready<'a>(
        &'a self,
        process: &'a LspProcess,
        file: &'a Path,
        warmup: &'a LspWarmup,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            // tsserver loads the configured project asynchronously
            // after the first document opens; until it has, a
            // definition query for an imported symbol answers with the
            // import binding itself (or nothing) instead of the
            // declaration it imports from. Readiness is that
            // cross-file answer arriving: probe the first imported
            // identifier until its definition lands in another file.
            let started = std::time::Instant::now();
            let Ok(uri) = file_uri(file) else {
                return;
            };
            let Ok(text) = std::fs::read_to_string(file) else {
                return;
            };
            let Some((line, character)) = first_import_position(&text) else {
                // Nothing imports anything: no cross-file answer to
                // wait for, and syntactic queries stand already.
                return;
            };
            let uri = uri.as_str().to_string();
            let probe = async {
                loop {
                    let answer = tokio::time::timeout(
                        warmup.probe_timeout(),
                        process.definition(&uri, line, character),
                    )
                    .await
                    .ok()
                    .and_then(Result::ok);
                    if answer.is_some_and(|value| resolves_elsewhere(&value, &uri)) {
                        tracing::debug!(
                            "typescript-language-server ready: the import probe on {} answered after {:.1}s",
                            file.display(),
                            started.elapsed().as_secs_f64(),
                        );
                        return;
                    }
                    tokio::time::sleep(warmup.probe_delay()).await;
                }
            };
            if tokio::time::timeout(warmup.timeout(), probe).await.is_err() {
                tracing::warn!(
                    "typescript-language-server did not get ready for {} within {}s — definitions may answer with the import itself while the project loads",
                    file.display(),
                    warmup.timeout().as_secs(),
                );
            }
        })
    }
}

/// The `(line, character)` of the first identifier in the file's first
/// `import` statement — the symbol whose definition only the loaded
/// project can resolve into another file. `None` when the file imports
/// nothing.
fn first_import_position(text: &str) -> Option<(u32, u32)> {
    for (line, line_text) in text.lines().enumerate() {
        let trimmed = line_text.trim_start();
        if !trimmed.starts_with("import ") && !trimmed.starts_with("import{") {
            continue;
        }
        // The first identifier after the `import` keyword — a named
        // import's brace entry or a default import's name.
        let rest = &trimmed["import".len()..];
        let offset = rest.find(|c: char| c.is_ascii_alphabetic() || c == '_')?;
        let byte = trimmed.len() - rest.len() + offset;
        return u32::try_from(line).ok().zip(u32::try_from(byte).ok());
    }
    None
}

/// Whether a `textDocument/definition` answer carries a location in a
/// file other than `uri` — the loaded project's cross-file answer,
/// against the unloaded fallback that points back at the import.
fn resolves_elsewhere(answer: &serde_json::Value, uri: &str) -> bool {
    let targets: Vec<&str> = match answer {
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                item.get("targetUri")
                    .or_else(|| item.get("uri"))
                    .and_then(serde_json::Value::as_str)
            })
            .collect(),
        _ => answer
            .get("targetUri")
            .or_else(|| answer.get("uri"))
            .and_then(serde_json::Value::as_str)
            .into_iter()
            .collect(),
    };
    targets.iter().any(|target| *target != uri)
}

/// The `@vue/typescript-plugin` package directory a walk up from
/// `start` finds first: `<dir>/node_modules/@vue/typescript-plugin`,
/// holding an `index.js`. `None` when no ancestor carries it.
fn vue_plugin_from(start: &Path) -> Option<PathBuf> {
    let mut dir = Some(start);
    while let Some(current) = dir {
        let candidate = current.join("node_modules/@vue/typescript-plugin");
        if candidate.join("index.js").is_file() {
            return Some(candidate);
        }
        dir = current.parent();
    }
    None
}

/// The plugin inside diffslicer's managed npm install, when the
/// auto-download has placed one there — the same
/// `<cache>/diffslicer-desktop/lsp/npm/node_modules` tree the desktop
/// installs `@vue/language-server` into.
fn managed_vue_plugin() -> Option<PathBuf> {
    let candidate =
        dirs::cache_dir()?.join("diffslicer-desktop/lsp/npm/node_modules/@vue/typescript-plugin");
    candidate.join("index.js").is_file().then_some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin_dir(root: &Path) -> PathBuf {
        let dir = root.join("node_modules/@vue/typescript-plugin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.js"), "").unwrap();
        dir
    }

    #[test]
    fn vue_plugin_from_finds_the_closest_ancestor() {
        let dir = tempfile::tempdir().unwrap();
        // The plugin at the project root, a nested app below it.
        let expected = plugin_dir(dir.path());
        let nested = dir.path().join("apps/web/src");
        std::fs::create_dir_all(&nested).unwrap();

        assert_eq!(vue_plugin_from(&nested), Some(expected.clone()));
        assert_eq!(vue_plugin_from(dir.path()), Some(expected));
    }

    #[test]
    fn vue_plugin_from_stops_at_the_closest_install() {
        let dir = tempfile::tempdir().unwrap();
        let _outer = plugin_dir(dir.path());
        let inner_root = dir.path().join("apps/web");
        let inner = plugin_dir(&inner_root);
        let nested = inner_root.join("src");
        std::fs::create_dir_all(&nested).unwrap();

        // The app's own install wins over the workspace root's.
        assert_eq!(vue_plugin_from(&nested), Some(inner));
    }

    #[test]
    fn vue_plugin_from_returns_none_without_an_install() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        assert_eq!(vue_plugin_from(&dir.path().join("src")), None);
        // A bare directory without an index.js does not count.
        let empty = dir.path().join("node_modules/@vue/typescript-plugin");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(vue_plugin_from(dir.path()), None);
    }

    #[test]
    fn initialization_options_name_the_plugin_for_vue() {
        let dir = tempfile::tempdir().unwrap();
        let expected = plugin_dir(dir.path());
        let cx = ServerContext {
            checkout: Some(dir.path()),
            anchor: Path::new(""),
            root: Path::new("/review"),
        };
        assert_eq!(
            TypeScript.initialization_options(&cx),
            Some(serde_json::json!({
                "plugins": [{
                    "name": "@vue/typescript-plugin",
                    "location": expected,
                    "languages": ["vue"],
                }],
            }))
        );
    }

    #[test]
    fn first_import_position_names_the_first_imported_identifier() {
        assert_eq!(
            first_import_position("import { ref } from 'vue'\nconst x = 1\n"),
            Some((0, 9))
        );
        assert_eq!(
            first_import_position("import App from './App.vue'\n"),
            Some((0, 7))
        );
        assert_eq!(
            first_import_position("// comment\nimport { a } from 'x'\n"),
            Some((1, 9))
        );
        assert_eq!(first_import_position("const x = 1\n"), None);
        assert_eq!(first_import_position("export const x = 1\n"), None);
    }

    #[test]
    fn resolves_elsewhere_separates_cross_file_answers() {
        let uri = "file:///proj/src/App.vue";
        // The unloaded fallback: the import binding itself.
        assert!(!resolves_elsewhere(
            &serde_json::json!([{ "uri": uri, "range": {} }]),
            uri
        ));
        // The loaded project: the declaration in another file.
        assert!(resolves_elsewhere(
            &serde_json::json!([{ "targetUri": "file:///proj/src/useCounter.ts", "range": {}, "targetSelectionRange": {} }]),
            uri
        ));
        // A scalar Location in another file counts too.
        assert!(resolves_elsewhere(
            &serde_json::json!({ "uri": "file:///proj/src/other.ts", "range": {} }),
            uri
        ));
        assert!(!resolves_elsewhere(&serde_json::Value::Null, uri));
        assert!(!resolves_elsewhere(&serde_json::json!([]), uri));
    }

    #[test]
    fn initialization_options_fall_back_to_the_review_root() {
        let dir = tempfile::tempdir().unwrap();
        let expected = plugin_dir(dir.path());
        let cx = ServerContext {
            checkout: None,
            anchor: Path::new(""),
            root: dir.path(),
        };
        assert_eq!(
            TypeScript.initialization_options(&cx).unwrap()["plugins"][0]["location"],
            serde_json::json!(expected)
        );
    }
}
