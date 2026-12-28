//! End-to-end smoke test against a real `@vue/language-server`.
//!
//! The server is an npm package, not something on `PATH`: point
//! `VUE_LANGUAGE_SERVER_BIN` at its `vue-language-server.js` bin file
//! (e.g. `.../node_modules/@vue/language-server/bin/`), or let the
//! desktop's auto-download install it once and take the path from
//! `<cache>/diffslicer-desktop/lsp/npm/node_modules/@vue/language-server/`.
//! Ignored by default so machines without it stay green:
//!
//! ```text
//! VUE_LANGUAGE_SERVER_BIN=/path/to/vue-language-server.js \
//!   cargo test -p diffslicer-core --test vue_smoke -- --ignored
//! ```
//!
//! The test earns its keep on the tsserver round-trip: the server blocks
//! every query until the client answers its `tsserver/request`
//! notifications, so without diffslicer's null responder the definitions come
//! back empty after a request timeout instead of listing the SFC's
//! symbols.

use std::{collections::HashMap, time::Instant};

use diffslicer_core::{
    LSPClient,
    config::{LSPConfig, LspTimeouts},
};

fn vue_client(bin: &str, project: &std::path::Path) -> LSPClient {
    let config: HashMap<String, LSPConfig> = [(
        "vue-language-server".to_string(),
        LSPConfig {
            // `--stdio` is not optional: the server refuses to start without it.
            cmd: vec!["node".to_string(), bin.to_string(), "--stdio".to_string()],
            file_extensions: vec!["vue".to_string()],
            root_markers: vec!["package.json".to_string()],
            language_ids: HashMap::new(),
        },
    )]
    .into();
    let timeouts = LspTimeouts {
        startup_secs: 30.0,
        request_secs: 10.0,
    };
    LSPClient::new(config, timeouts, project)
}

#[tokio::test]
#[ignore = "requires @vue/language-server; set VUE_LANGUAGE_SERVER_BIN"]
async fn definitions_list_the_sfc_symbols() {
    let Ok(bin) = std::env::var("VUE_LANGUAGE_SERVER_BIN") else {
        eprintln!("skipping: VUE_LANGUAGE_SERVER_BIN is not set");
        return;
    };

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        "{\"name\":\"smoke\",\"version\":\"1.0.0\"}",
    )
    .unwrap();
    let component = dir.path().join("src/Component.vue");
    std::fs::create_dir_all(component.parent().unwrap()).unwrap();
    std::fs::write(
        &component,
        "<template>\n  <div>{{ msg }}</div>\n</template>\n\n<script setup lang=\"ts\">\nconst msg: string = \"hello\";\n</script>\n",
    )
    .unwrap();

    let mut client = vue_client(&bin, dir.path());
    let started = Instant::now();
    let definitions = client
        .definitions_in_file(component.as_path(), None)
        .await
        .unwrap();
    // A deadlocked server answers empty only after the full request
    // timeout; a live one is done in a fraction of a second.
    assert!(
        started.elapsed().as_secs() < 10,
        "the query took {:?} — the tsserver round-trip was not answered",
        started.elapsed()
    );
    let names: Vec<_> = definitions
        .iter()
        .filter_map(|d| d.name.as_deref())
        .collect();
    assert!(names.contains(&"template"), "got {names:?}");
    assert!(names.contains(&"msg"), "got {names:?}");

    client.shutdown().await;
}

/// A Vue project fixture: a counter composable and an SFC importing
/// it, with `@vue/typescript-plugin` symlinked into the project's
/// `node_modules` as a real Vue project's carries it. Returns the
/// SFC's path.
fn vue_fixture(dir: &std::path::Path, plugin: &str) -> std::path::PathBuf {
    std::fs::write(
        dir.join("package.json"),
        "{\"name\":\"smoke\",\"version\":\"1.0.0\"}",
    )
    .unwrap();
    std::fs::write(
        dir.join("tsconfig.json"),
        "{\"compilerOptions\":{\"target\":\"ES2020\",\"module\":\"ESNext\",\"moduleResolution\":\"bundler\",\"strict\":true,\"jsx\":\"preserve\"},\"include\":[\"src\"]}",
    )
    .unwrap();
    let plugin_link = dir.join("node_modules/@vue/typescript-plugin");
    std::fs::create_dir_all(plugin_link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(plugin, &plugin_link).unwrap();
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("useCounter.ts"),
        "export function useCounter() {\n  return { count: 0 };\n}\nexport const STEPS = [1, 5];\n",
    )
    .unwrap();
    let app = src.join("App.vue");
    std::fs::write(
        &app,
        "<script setup lang=\"ts\">\nimport { STEPS, useCounter } from './useCounter'\n\nconst { count } = useCounter()\n</script>\n\n<template>\n  <p>{{ count }}</p>\n</template>\n",
    )
    .unwrap();
    app
}

/// A client whose only server is `typescript-language-server`, with
/// the `vue` language id the `.vue` position queries open with.
fn typescript_client(ts_bin: String, project: &std::path::Path) -> LSPClient {
    let config: HashMap<String, LSPConfig> = [(
        "typescript-language-server".to_string(),
        LSPConfig {
            cmd: vec![ts_bin, "--stdio".to_string()],
            file_extensions: vec!["ts".to_string(), "js".to_string()],
            root_markers: vec!["package.json".to_string()],
            language_ids: [("vue".to_string(), "vue".to_string())].into(),
        },
    )]
    .into();
    LSPClient::new(
        config,
        LspTimeouts {
            startup_secs: 30.0,
            request_secs: 30.0,
        },
        project,
    )
}

/// Go-to-definition from a `.vue` file, answered by
/// `typescript-language-server` with `@vue/typescript-plugin` loaded —
/// the Vue language server registers no TypeScript semantic plugin and
/// answers these empty. Needs both servers on `PATH` (or the env-var
/// binaries below) and the plugin, symlinked into the fixture's
/// `node_modules` so the adapter's walk finds it:
///
/// ```text
/// TS_LANGUAGE_SERVER_BIN=typescript-language-server \
///   VUE_TS_PLUGIN=/path/to/node_modules/@vue/typescript-plugin \
///   cargo test -p diffslicer-core --test vue_smoke -- --ignored
/// ```
#[tokio::test]
#[ignore = "requires typescript-language-server and @vue/typescript-plugin; set TS_LANGUAGE_SERVER_BIN and VUE_TS_PLUGIN"]
async fn go_to_definition_from_a_vue_file() {
    let (Ok(ts_bin), Ok(plugin)) = (
        std::env::var("TS_LANGUAGE_SERVER_BIN"),
        std::env::var("VUE_TS_PLUGIN"),
    ) else {
        eprintln!("skipping: TS_LANGUAGE_SERVER_BIN or VUE_TS_PLUGIN is not set");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let app = vue_fixture(dir.path(), &plugin);
    let mut client = typescript_client(ts_bin, dir.path());

    // Prewarm starts the server and waits for tsserver's project to
    // load — without it, definition queries answer with the import
    // binding itself while the project is still indexing.
    client.prewarm(&[app.as_path()], None).await;

    // The import's `useCounter` (line 1, char 20) lands on its
    // declaration in `useCounter.ts`.
    let defs = client
        .go_to_definition(
            &app,
            lsp_types::Position {
                line: 1,
                character: 20,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        defs.len(),
        1,
        "the import should resolve to one definition: {defs:?}"
    );
    let target = &defs[0];
    assert!(
        target.uri.path().as_str().ends_with("src/useCounter.ts"),
        "the definition should live in useCounter.ts: {target:?}"
    );
    assert_eq!(
        target.range.start,
        lsp_types::Position {
            line: 0,
            character: 16
        }
    );

    // The template's `{{ count }}` (line 7, char 8) lands on the
    // destructuring it binds.
    let defs = client
        .go_to_definition(
            &app,
            lsp_types::Position {
                line: 7,
                character: 8,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        defs.len(),
        1,
        "the template binding should resolve: {defs:?}"
    );
    assert!(
        defs[0].uri.path().as_str().ends_with("src/App.vue"),
        "the template binding resolves inside the SFC: {:?}",
        defs[0]
    );
    assert_eq!(
        defs[0].range.start,
        lsp_types::Position {
            line: 3,
            character: 8
        }
    );

    client.shutdown().await;
}
