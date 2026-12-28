use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
};

use lsp_types::{Position, Range};

use crate::{
    config::LspWarmup,
    lsp::{
        client::file_uri,
        definitions::Definition,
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
    fn position_query_extensions(&self) -> Option<&'static [&'static str]> {
        // The dialects its `file_extensions` list, plus `vue`: with
        // `@vue/typescript-plugin` loaded, tsserver answers SFC
        // position queries through the virtual files it generates.
        // Document symbols stay on the Vue server — the plugin's
        // `documentSymbol` for a `.vue` file comes back empty.
        Some(&["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx", "vue"])
    }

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
                // Prompt answers that never go cross-file are not a
                // project still loading — they are the answer the
                // server has: no Vue plugin loaded, or the first
                // import resolving only locally. Waiting out the
                // deadline for a cross-file answer that cannot come
                // stalls every review on the file, so a run of such
                // answers ends the wait the way rust-analyzer's
                // symbol-less rounds do. A probe that times out or
                // errors is the server still busy, and resets the
                // count.
                let mut local_rounds = 0;
                loop {
                    let answer = tokio::time::timeout(
                        warmup.probe_timeout(),
                        process.definition(&uri, line, character),
                    )
                    .await
                    .ok()
                    .and_then(Result::ok);
                    match answer {
                        Some(value) if resolves_elsewhere(&value, &uri) => {
                            tracing::debug!(
                                "typescript-language-server ready: the import probe on {} answered after {:.1}s",
                                file.display(),
                                started.elapsed().as_secs_f64(),
                            );
                            return;
                        }
                        Some(_) => {
                            local_rounds += 1;
                            if local_rounds >= warmup.symbolless_rounds() {
                                tracing::debug!(
                                    "typescript-language-server: the import probe on {} answered locally {} rounds running — treating the server as ready",
                                    file.display(),
                                    local_rounds,
                                );
                                return;
                            }
                        }
                        None => local_rounds = 0,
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

    fn resolve_definition_alias<'a>(
        &'a self,
        definition: &'a Definition,
    ) -> Pin<Box<dyn Future<Output = Option<Definition>> + Send + 'a>> {
        Box::pin(async move {
            // A declaration that is nothing but a re-export of another
            // file — `ShowcaseSection: typeof import("../../components/showcase/Section.vue")['default']`,
            // as Nuxt's generated `components.d.ts` writes every
            // auto-registered component — is not the definition the
            // click wants: tsserver answers with that alias line, and
            // the file it imports is the real target. Follow any such
            // `typeof import(...)` alias, whatever file carries it —
            // generated declarations from other tools write the same
            // shape, under any name. Answers not standing on such a
            // line, or whose import does not land on a file that
            // exists, stand as answered.
            let path = definition_path(definition)?;
            let text = tokio::fs::read_to_string(&path).await.ok()?;
            let line = text.lines().nth(definition.range.start.line as usize)?;
            let (name, specifier) = typeof_import_alias(line)?;
            let target = resolve_import_target(&path, &specifier)?;
            if target == path {
                return None;
            }
            Some(Definition {
                server: definition.server.clone(),
                uri: file_uri(&target).ok()?,
                range: Range {
                    start: Position {
                        line: 0,
                        character: 0,
                    },
                    end: Position {
                        line: 0,
                        character: 0,
                    },
                },
                name: Some(name),
                kind: None,
            })
        })
    }
}

/// The on-disk path a definition's URI names, decoded.
fn definition_path(definition: &Definition) -> Option<PathBuf> {
    let decoded = urlencoding::decode(definition.uri.path().as_str()).ok()?;
    Some(PathBuf::from(decoded.as_ref()))
}

/// The `(name, import specifier)` a `typeof import(...)` alias line
/// declares — `ShowcaseSection: typeof import("../../components/showcase/Section.vue")['default']`
/// gives `("ShowcaseSection", "../../components/showcase/Section.vue")`.
/// The alias may name the module itself (`typeof import("./foo")`) or
/// its default export (`['default']`, `["default"]`, `.default`);
/// other members point at a named export, not the file, and are not
/// followed. A leading `export declare const` and the like ride along
/// — the name is the identifier before the colon.
fn typeof_import_alias(line: &str) -> Option<(String, String)> {
    let (name_part, rest) = line.split_once(':')?;
    let name = name_part.split_whitespace().last()?;
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        || !name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
    {
        return None;
    }
    let rest = rest.trim_start();
    let rest = rest.strip_prefix("typeof import(")?;
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let end = rest[1..].find(quote)? + 1;
    let specifier = &rest[1..end];
    let tail = rest[end + 1..].trim();
    let tail = tail.strip_suffix(';').unwrap_or(tail).trim();
    if specifier.is_empty() || !tail.starts_with(')') {
        return None;
    }
    let member = tail[1..].trim();
    let default_only = member.is_empty()
        || member == "['default']"
        || member == "[\"default\"]"
        || member == ".default";
    default_only.then(|| (name.to_string(), specifier.to_string()))
}

/// The file a `typeof import(...)` specifier names, resolved against
/// the declaration file's directory and normalized lexically — `..`
/// and `.` segments collapse without touching the filesystem. A
/// specifier with an extension stands as written (the caller checks
/// it exists); without one, the first existing candidate wins —
/// `<name>.ts`, `.tsx`, `.js`, `.vue`, then `<name>/index.*` in the
/// same order.
fn resolve_import_target(base: &Path, specifier: &str) -> Option<PathBuf> {
    let path = base.parent()?.join(specifier);
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::CurDir => {}
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.extension().is_some() {
        return Some(normalized);
    }
    for ext in ["ts", "tsx", "js", "vue"] {
        let candidate = normalized.with_extension(ext);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    for ext in ["ts", "tsx", "js", "vue"] {
        let candidate = normalized.join(format!("index.{ext}"));
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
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
    use std::str::FromStr;

    use super::*;

    fn plugin_dir(root: &Path) -> PathBuf {
        let dir = root.join("node_modules/@vue/typescript-plugin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.js"), "").unwrap();
        dir
    }

    #[test]
    fn position_queries_cover_the_dialects_and_vue() {
        let extensions = TypeScript.position_query_extensions().unwrap();
        for ext in ["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx", "vue"] {
            assert!(extensions.contains(&ext), "missing `{ext}`");
        }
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
    fn typeof_import_alias_parses_the_reexport_shapes() {
        assert_eq!(
            typeof_import_alias(
                "  ShowcaseSection: typeof import(\"../../components/showcase/Section.vue\")['default']"
            ),
            Some((
                "ShowcaseSection".to_string(),
                "../../components/showcase/Section.vue".to_string()
            ))
        );
        // Single quotes, a trailing semicolon, and the module itself
        // (no default member) stand too.
        assert_eq!(
            typeof_import_alias(
                "MyButton: typeof import('../components/MyButton.vue')['default'];"
            ),
            Some((
                "MyButton".to_string(),
                "../components/MyButton.vue".to_string()
            ))
        );
        assert_eq!(
            typeof_import_alias("export declare const Foo: typeof import('./foo')"),
            Some(("Foo".to_string(), "./foo".to_string()))
        );
        assert_eq!(
            typeof_import_alias("Foo: typeof import(\"./foo\").default"),
            Some(("Foo".to_string(), "./foo".to_string()))
        );
        // Not a re-export alias: a plain type, a named member, a
        // different declaration shape.
        assert_eq!(typeof_import_alias("  SomeType: string"), None);
        assert_eq!(
            typeof_import_alias("  X: typeof import('./x')['other']"),
            None
        );
        assert_eq!(typeof_import_alias("  X: typeof import('./x').named"), None);
        assert_eq!(typeof_import_alias("const x = 1"), None);
    }

    #[test]
    fn resolve_import_target_normalizes_and_probes_extensionless_names() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("types/anything.d.ts");
        std::fs::create_dir_all(base.parent().unwrap()).unwrap();
        // With an extension the specifier stands as written.
        assert_eq!(
            resolve_import_target(&base, "../components/showcase/Section.vue"),
            Some(dir.path().join("components/showcase/Section.vue"))
        );
        // Extensionless: the first existing candidate wins.
        let ts = dir.path().join("lib/foo.ts");
        std::fs::create_dir_all(ts.parent().unwrap()).unwrap();
        std::fs::write(&ts, "").unwrap();
        assert_eq!(resolve_import_target(&base, "../lib/foo"), Some(ts));
        // Then the index form.
        let index = dir.path().join("lib/bar/index.vue");
        std::fs::create_dir_all(index.parent().unwrap()).unwrap();
        std::fs::write(&index, "").unwrap();
        assert_eq!(resolve_import_target(&base, "../lib/bar"), Some(index));
        // Nothing on disk: no target.
        assert_eq!(resolve_import_target(&base, "../lib/missing"), None);
    }

    #[tokio::test]
    async fn resolve_definition_alias_follows_a_typeof_import_in_any_file() {
        // The alias lives in an arbitrarily named declaration file —
        // the shape is what counts, not the filename or its home.
        let dir = tempfile::tempdir().unwrap();
        let component = dir.path().join("components/showcase/Section.vue");
        std::fs::create_dir_all(component.parent().unwrap()).unwrap();
        std::fs::write(&component, "<template />\n").unwrap();
        let dts = dir.path().join("generated/registry.d.ts");
        std::fs::create_dir_all(dts.parent().unwrap()).unwrap();
        std::fs::write(
            &dts,
            "export interface Registry {\n  ShowcaseSection: typeof import('../components/showcase/Section.vue')['default']\n}\n",
        )
        .unwrap();
        let definition = Definition {
            server: "typescript-language-server".to_string(),
            uri: lsp_types::Uri::from_str(&format!("file://{}", dts.display())).unwrap(),
            range: Range {
                start: Position {
                    line: 1,
                    character: 2,
                },
                end: Position {
                    line: 1,
                    character: 17,
                },
            },
            name: None,
            kind: None,
        };
        let rewritten = TypeScript
            .resolve_definition_alias(&definition)
            .await
            .unwrap();
        assert_eq!(rewritten.uri.path().as_str(), component.to_string_lossy());
        assert_eq!(rewritten.name.as_deref(), Some("ShowcaseSection"));

        // A definition standing on a non-alias line stands as answered.
        let plain = Definition {
            range: Range {
                start: Position {
                    line: 0,
                    character: 0,
                },
                end: Position {
                    line: 0,
                    character: 0,
                },
            },
            ..definition.clone()
        };
        assert!(TypeScript.resolve_definition_alias(&plain).await.is_none());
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
