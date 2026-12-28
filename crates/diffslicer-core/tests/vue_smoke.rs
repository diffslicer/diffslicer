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

/// With both servers configured, asking the Vue server for a file's
/// symbols starts `typescript-language-server` as its peer and the
/// Vue server's `tsserver/request` round-trips are forwarded to it
/// instead of answered null — the hybrid mode nvim-lspconfig's
/// `vue_ls` uses. A deadlock on the round-trip would only surface as
/// the request timeout, so the query must finish well inside it.
#[tokio::test]
#[ignore = "requires @vue/language-server, typescript-language-server and @vue/typescript-plugin; set VUE_LANGUAGE_SERVER_BIN, TS_LANGUAGE_SERVER_BIN and VUE_TS_PLUGIN"]
async fn definitions_list_the_sfc_symbols_with_a_forwarding_peer() {
    let (Ok(vue_bin), Ok(ts_bin), Ok(plugin)) = (
        std::env::var("VUE_LANGUAGE_SERVER_BIN"),
        std::env::var("TS_LANGUAGE_SERVER_BIN"),
        std::env::var("VUE_TS_PLUGIN"),
    ) else {
        eprintln!(
            "skipping: VUE_LANGUAGE_SERVER_BIN, TS_LANGUAGE_SERVER_BIN or VUE_TS_PLUGIN is not set"
        );
        return;
    };

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        "{\"name\":\"smoke\",\"version\":\"1.0.0\"}",
    )
    .unwrap();
    // The peer's adapter finds the plugin by walking up from the
    // root, so the fixture carries it the way a real Vue project does.
    let plugin_link = dir.path().join("node_modules/@vue/typescript-plugin");
    std::fs::create_dir_all(plugin_link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&plugin, &plugin_link).unwrap();
    let component = dir.path().join("src/Component.vue");
    std::fs::create_dir_all(component.parent().unwrap()).unwrap();
    std::fs::write(
        &component,
        "<template>\n  <div>{{ msg }}</div>\n</template>\n\n<script setup lang=\"ts\">\nconst msg: string = \"hello\";\n</script>\n",
    )
    .unwrap();

    let config: HashMap<String, LSPConfig> = [
        (
            "vue-language-server".to_string(),
            LSPConfig {
                cmd: vec!["node".to_string(), vue_bin, "--stdio".to_string()],
                file_extensions: vec!["vue".to_string()],
                root_markers: vec!["package.json".to_string()],
                language_ids: HashMap::new(),
            },
        ),
        (
            "typescript-language-server".to_string(),
            LSPConfig {
                cmd: vec![ts_bin, "--stdio".to_string()],
                file_extensions: vec!["ts".to_string(), "js".to_string()],
                root_markers: vec!["package.json".to_string()],
                language_ids: [("vue".to_string(), "vue".to_string())].into(),
            },
        ),
    ]
    .into();
    let timeouts = LspTimeouts {
        startup_secs: 30.0,
        request_secs: 10.0,
    };
    let mut client = LSPClient::new(config, timeouts, dir.path());
    let started = Instant::now();
    let definitions = client
        .definitions_in_file(component.as_path(), None)
        .await
        .unwrap();
    assert!(
        started.elapsed().as_secs() < 10,
        "the query took {:?} — the tsserver round-trip was not forwarded",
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

/// A Nuxt fixture: a component under `components/` and the generated
/// `.nuxt/types/components.d.ts` declaring it as an auto-registered
/// global. Returns the declaration file's path.
fn nuxt_fixture(dir: &std::path::Path, plugin: &str) -> std::path::PathBuf {
    std::fs::write(
        dir.join("package.json"),
        "{\"name\":\"smoke\",\"version\":\"1.0.0\"}",
    )
    .unwrap();
    std::fs::write(
        dir.join("tsconfig.json"),
        "{\"compilerOptions\":{\"target\":\"ES2020\",\"module\":\"ESNext\",\"moduleResolution\":\"bundler\",\"strict\":true,\"jsx\":\"preserve\"},\"include\":[\"src\",\"components\",\".nuxt/types/**/*.d.ts\"]}",
    )
    .unwrap();
    let plugin_link = dir.join("node_modules/@vue/typescript-plugin");
    std::fs::create_dir_all(plugin_link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(plugin, &plugin_link).unwrap();
    let component = dir.join("components/showcase/Section.vue");
    std::fs::create_dir_all(component.parent().unwrap()).unwrap();
    std::fs::write(
        &component,
        "<script setup lang=\"ts\">\ndefineProps<{ title: string }>()\n</script>\n\n<template>\n  <section>{{ title }}</section>\n</template>\n",
    )
    .unwrap();
    let dts = dir.join(".nuxt/types/components.d.ts");
    std::fs::create_dir_all(dts.parent().unwrap()).unwrap();
    std::fs::write(
        &dts,
        "import type { DefineComponent, ComponentOptions } from 'vue'\nimport type { FunctionalComponent, Ref } from '@vue/runtime-core'\n\nexport interface GlobalComponents {\n  ShowcaseSection: typeof import(\"../../components/showcase/Section.vue\")['default']\n}\n\ndeclare module '@vue/runtime-core' {\n  export interface GlobalComponents extends GlobalComponents {}\n}\n",
    )
    .unwrap();
    dts
}

/// A definition on a Nuxt `components.d.ts` auto-registration follows
/// the `typeof import(...)` alias to the component itself, instead of
/// landing on the generated declaration. Same prerequisites as
/// [`go_to_definition_from_a_vue_file`].
#[tokio::test]
#[ignore = "requires typescript-language-server and @vue/typescript-plugin; set TS_LANGUAGE_SERVER_BIN and VUE_TS_PLUGIN"]
async fn go_to_definition_follows_nuxt_components_dts() {
    let (Ok(ts_bin), Ok(plugin)) = (
        std::env::var("TS_LANGUAGE_SERVER_BIN"),
        std::env::var("VUE_TS_PLUGIN"),
    ) else {
        eprintln!("skipping: TS_LANGUAGE_SERVER_BIN or VUE_TS_PLUGIN is not set");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let dts = nuxt_fixture(dir.path(), &plugin);
    // Claim `d.ts` too, so the declaration file itself is queryable:
    // tsserver answers its own alias line, and the client follows it.
    let config: HashMap<String, LSPConfig> = [(
        "typescript-language-server".to_string(),
        LSPConfig {
            cmd: vec![ts_bin, "--stdio".to_string()],
            file_extensions: vec!["ts".to_string(), "d.ts".to_string()],
            root_markers: vec!["package.json".to_string()],
            language_ids: [("d.ts".to_string(), "typescript".to_string())].into(),
        },
    )]
    .into();
    let mut client = LSPClient::new(
        config,
        LspTimeouts {
            startup_secs: 30.0,
            request_secs: 30.0,
        },
        dir.path(),
    );

    // The `ShowcaseSection` entry (line 4, char 3) in the generated
    // declaration.
    let defs = client
        .go_to_definition(
            &dts,
            lsp_types::Position {
                line: 4,
                character: 3,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        defs.len(),
        1,
        "the alias should resolve to one definition: {defs:?}"
    );
    assert!(
        defs[0]
            .uri
            .path()
            .as_str()
            .ends_with("components/showcase/Section.vue"),
        "the definition should land on the component, not the generated declaration: {:?}",
        defs[0]
    );
    assert_eq!(defs[0].name.as_deref(), Some("ShowcaseSection"));

    client.shutdown().await;
}

/// Without `@vue/typescript-plugin` anywhere the definition probe
/// can never answer cross-file — prewarm must end on its own stable
/// local answers instead of waiting out the warmup deadline (60s by
/// default). The managed-install fallback is pointed at an empty
/// cache dir, and the fixture carries TypeScript but no Vue plugin.
/// Needs `TS_LANGUAGE_SERVER_BIN` and a global TypeScript install
/// (`TYPESCRIPT_DIR`, defaulting to `~/.local/lib/node_modules/typescript`).
#[tokio::test]
#[ignore = "requires typescript-language-server; set TS_LANGUAGE_SERVER_BIN"]
async fn prewarm_without_the_vue_plugin_ends_promptly() {
    let Ok(ts_bin) = std::env::var("TS_LANGUAGE_SERVER_BIN") else {
        eprintln!("skipping: TS_LANGUAGE_SERVER_BIN is not set");
        return;
    };
    let ts_dir = std::env::var("TYPESCRIPT_DIR").unwrap_or_else(|_| {
        format!(
            "{}/.local/lib/node_modules/typescript",
            std::env::var("HOME").unwrap()
        )
    });
    if !std::path::Path::new(&ts_dir).join("bin/tsserver").exists() {
        eprintln!("skipping: no TypeScript install at {ts_dir}");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        "{\"name\":\"smoke\",\"version\":\"1.0.0\"}",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("tsconfig.json"),
        "{\"compilerOptions\":{\"target\":\"ES2020\",\"module\":\"ESNext\",\"moduleResolution\":\"bundler\",\"strict\":true},\"include\":[\"src\"]}",
    )
    .unwrap();
    let node_modules = dir.path().join("node_modules");
    std::fs::create_dir_all(&node_modules).unwrap();
    std::os::unix::fs::symlink(&ts_dir, node_modules.join("typescript")).unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("useCounter.ts"),
        "export function useCounter() { return { count: 0 }; }\n",
    )
    .unwrap();
    let app = src.join("App.vue");
    std::fs::write(
        &app,
        "<script setup lang=\"ts\">\nimport { useCounter } from './useCounter'\nconst { count } = useCounter()\n</script>\n\n<template>\n  <p>{{ count }}</p>\n</template>\n",
    )
    .unwrap();

    // No managed install to fall back on. One test process per test,
    // so the env change cannot leak into a sibling.
    let empty_cache = tempfile::tempdir().unwrap();
    // SAFETY: single-threaded test process, no other thread reads env.
    unsafe { std::env::set_var("XDG_CACHE_HOME", empty_cache.path()) };

    let mut client = typescript_client(ts_bin, dir.path());
    let started = std::time::Instant::now();
    client.prewarm(&[app.as_path()], None).await;
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "prewarm without the Vue plugin took {:?} — the readiness probe waited out the deadline",
        started.elapsed()
    );
    client.shutdown().await;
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
