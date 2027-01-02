//! The peek side of the worker: the queries the peek sheets and the
//! hover card ask — the symbol under the pointer resolved through the
//! target's language servers (definitions first, references when the
//! definition answers with nothing new), the file's content from the
//! checkout the sheet would open at, the docs a hover asks for with the
//! definition flag riding along — and the family's job dispatch. The
//! protocol (`Job`, `Outcome`, the peek vocabulary) stays in the
//! worker's root; the bodies ride here.

use diffslicer_core::{Definition, LSPClient};

use super::{
    HoverOutcome, Job, Outcome, PeekContext, PeekFileOutcome, PeekKind, PeekLocation, PeekOutcome,
    ProjectSession, ReviewTarget,
};

/// The preview window's reach above and below a hit: two lines of
/// context on either side of the location's own line — five in all.
const PEEK_CONTEXT_RADIUS: usize = 2;

/// The lines around `line` (one-based, the sheet's unit) in the
/// checkout's copy of `path`, the hit's own line marked. An unreadable
/// file — deleted, binary, or beyond reading — leaves the picker's row
/// bare rather than failing the whole query.
async fn peek_context(path: &std::path::Path, line: usize) -> Option<PeekContext> {
    let bytes = tokio::fs::read(path).await.ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let all: Vec<&str> = text.lines().collect();
    if all.is_empty() {
        return None;
    }
    // The window: the hit's line with [`PEEK_CONTEXT_RADIUS`] above and
    // below — clamped to the file's edges, so a hit near the top or the
    // bottom still shows what the checkout holds around it.
    let last_line = all.len() - 1;
    let first = line.saturating_sub(PEEK_CONTEXT_RADIUS + 1).min(last_line);
    let last = (first + 2 * PEEK_CONTEXT_RADIUS + 1).min(all.len());
    Some(PeekContext {
        lines: all[first..last]
            .iter()
            .map(|line| (*line).to_owned())
            .collect(),
        index: line.saturating_sub(1).saturating_sub(first),
    })
}

/// Each location's preview: the lines around it, read from the root
/// the sheet would open the file at — an absolute path (a definition
/// outside the project) joins past the root and reads where it stands.
/// Best-effort — a file the root does not hold leaves its row bare
/// rather than souring the query.
async fn attach_peek_context(root: &std::path::Path, locations: &mut [PeekLocation]) {
    for location in locations.iter_mut() {
        location.context = peek_context(&root.join(&location.path), location.line).await;
    }
}

/// The peek family's jobs: the symbol queries and the file read. Each
/// asks the session — its servers or its checkout — and answers the
/// job's reply with what came back.
pub(super) fn run_peek_job(
    runtime: &tokio::runtime::Runtime,
    session: &mut Option<ProjectSession>,
    job: Job,
) {
    match job {
        Job::Peek {
            target,
            file,
            line,
            character,
            reply,
        } => {
            let outcome = runtime.block_on(peek(session.as_mut(), &target, &file, line, character));
            if let Err(err) = &outcome {
                tracing::error!(
                    "peek at {}:{}:{} failed: {err}",
                    file.display(),
                    line,
                    character
                );
            }
            let _ = reply.send(Outcome::Peek(outcome));
        }
        Job::PeekFile {
            target,
            path,
            reply,
        } => {
            let outcome = runtime.block_on(peek_file(session.as_mut(), &target, &path));
            if let Err(err) = &outcome {
                tracing::error!("peek file `{}` failed: {err}", path.display());
            }
            let _ = reply.send(Outcome::PeekFile(outcome));
        }
        Job::Hover {
            target,
            file,
            line,
            character,
            reply,
        } => {
            let outcome =
                runtime.block_on(hover(session.as_mut(), &target, &file, line, character));
            if let Err(err) = &outcome {
                tracing::error!(
                    "hover at {}:{}:{} failed: {err}",
                    file.display(),
                    line,
                    character
                );
            }
            let _ = reply.send(Outcome::Hover(outcome));
        }
        _ => unreachable!("only the peek family's jobs arrive"),
    }
}

/// The peek query a Ctrl/Cmd+click asks for: the symbol at
/// `file`:`line`:`character` (zero-based, the LSP unit) through the
/// target's language servers — definitions first, references when the
/// servers answer nothing about the spot. A click standing on the
/// definition itself answers with that spot and nothing new, so the
/// self-locations drop out (see [`peek_locations`]) and the references
/// fallback carries the click to the symbol's usages instead. A
/// definition outside the project — the standard library, a vendored
/// dependency — rides as its absolute path, so the sheet opens the file
/// where it stands; but such a symbol never falls back to references:
/// searching every reference of a symbol defined outside the project is
/// a slow trip that fails as often as it lands. Every survivor rides a
/// preview — the file's lines around it (see [`attach_peek_context`]).
async fn peek(
    session: Option<&mut ProjectSession>,
    target: &ReviewTarget,
    file: &std::path::Path,
    line: u32,
    character: u32,
) -> Result<PeekOutcome, String> {
    let Some(session) = session else {
        return Err(tr!("errors.no_project").to_owned());
    };
    let started = std::time::Instant::now();
    // The checkout the sheets open files at — the same root
    // [`peek_file`] reads from, so a preview shows what the sheet will.
    let root = if target.uses_worktree() {
        session.worktree.clone()
    } else {
        session.repo.clone()
    };
    // The same splitter the review runs on: its servers are the ones
    // the diff's language was ensured on.
    let client = if target.uses_worktree() {
        session.branch.lsp()
    } else {
        session.main.lsp()
    };
    let position = diffslicer_core::Position { line, character };
    let definitions = client
        .go_to_definition(file, position, None)
        .await
        .map_err(crate::i18n::core_error)?;
    let (mut locations, outside_project) =
        peek_locations(client, definitions, file, line, character, true);
    // Nothing left to travel to and nothing pointing outside — the
    // servers knew nothing about the spot, or every answer was the
    // click's own. The references carry the click somewhere new: the
    // declaration itself stays out of them, and any self-locations drop
    // as above. An outside-project definition stands down the search:
    // its location rides (or, when it is the click's own spot, the flag
    // it left behind stands in for it), so a symbol defined outside
    // the project never lists references.
    let kind = if locations.is_empty() && !outside_project {
        let references = client
            .find_references(file, position, None)
            .await
            .map_err(crate::i18n::core_error)?;
        // References stay in-project: an outside hit is not a place
        // the review travels to from a references list.
        locations = peek_locations(client, references, file, line, character, false).0;
        PeekKind::References
    } else {
        PeekKind::Definition
    };
    attach_peek_context(&root, &mut locations).await;
    tracing::debug!(
        "peek {}:{}:{} → {kind:?} — {} location(s), outside_project={outside_project} in {:.1}s",
        file.display(),
        line,
        character,
        locations.len(),
        started.elapsed().as_secs_f64(),
    );
    Ok(PeekOutcome {
        kind,
        locations,
        outside_project,
    })
}

/// A server's answer as peek locations: repo-relative paths for files
/// inside the project, minus the locations standing on the click
/// itself. Some servers answer the declaration when the definition is
/// asked of a name that is one; that location says nothing new about
/// where to travel, so it drops. With `allow_outside`, a definition
/// outside the project — the standard library, a vendored dependency —
/// rides as its absolute path instead: the sheet opens the file where
/// it stands. Without it, such locations drop. The flag says whether
/// the answer held any location outside the project: even when every
/// such location dropped as the click's own spot, their presence tells
/// the caller the symbol is defined outside the project — an answer
/// in its own right, not a silence to search references over.
fn peek_locations(
    client: &LSPClient,
    definitions: Vec<Definition>,
    file: &std::path::Path,
    line: u32,
    character: u32,
    allow_outside: bool,
) -> (Vec<PeekLocation>, bool) {
    let mut found = Vec::new();
    let mut outside = false;
    for definition in definitions {
        let path = match client.relative_path(&definition.uri) {
            Some(path) => path,
            None if allow_outside => match client.absolute_path(&definition.uri) {
                // A `file://` URI outside the project rides as-is.
                Some(path) => {
                    outside = true;
                    path
                }
                // Not a file at all — nothing to open.
                None => continue,
            },
            None => {
                outside = true;
                continue;
            }
        };
        if path.as_path() == file && stands_on_the_click(&definition.range, line, character) {
            continue;
        }
        found.push(PeekLocation {
            path,
            line: definition.range.start.line as usize + 1,
            name: definition.name.clone(),
            range: Some((
                definition.range.start.line as usize,
                definition.range.start.character as usize,
                definition.range.end.line as usize,
                definition.range.end.character as usize,
            )),
            // The preview rides on afterwards — [`attach_peek_context`].
            context: None,
        });
    }
    (found, outside)
}

/// Whether `(line, character)` — zero-based, the LSP unit — stands
/// inside `range`: the location is the spot the click landed on, not a
/// destination away from it.
fn stands_on_the_click(range: &diffslicer_core::Range, line: u32, character: u32) -> bool {
    (line, character) >= (range.start.line, range.start.character)
        && (line, character) <= (range.end.line, range.end.character)
}

/// A peek sheet's file content: the whole file as the checkout the
/// target's splitter is rooted at holds it — the worktree for a branch
/// review, the project itself for a staged one. An absolute `path` — a
/// definition outside the project — joins past the root and reads
/// where it stands.
async fn peek_file(
    session: Option<&mut ProjectSession>,
    target: &ReviewTarget,
    path: &std::path::Path,
) -> Result<PeekFileOutcome, String> {
    let Some(session) = session else {
        return Err(tr!("errors.no_project").to_owned());
    };
    let root = if target.uses_worktree() {
        &session.worktree
    } else {
        &session.repo
    };
    let resolved = root.join(path);
    let content = tokio::fs::read(&resolved)
        .await
        .map_err(|err| tr!("errors.read", path = resolved.display(), err = err))?;
    Ok(PeekFileOutcome {
        path: path.to_path_buf(),
        content: String::from_utf8_lossy(&content).into_owned(),
    })
}

/// The hover answer a Ctrl/Cmd+hover asks for: the symbol at
/// `file`:`line`:`character` (zero-based, the LSP unit) through the
/// target's language servers. The same splitter the review runs on —
/// its servers are the ones the diff's language was ensured on. The
/// definition probe rides the same query — the worker runs one job at
/// a time, and two dispatched at once would squash each other — so
/// the flag the underline draws by lands with the docs.
async fn hover(
    session: Option<&mut ProjectSession>,
    target: &ReviewTarget,
    file: &std::path::Path,
    line: u32,
    character: u32,
) -> Result<HoverOutcome, String> {
    let Some(session) = session else {
        return Err(tr!("errors.no_project").to_owned());
    };
    let client = if target.uses_worktree() {
        session.branch.lsp()
    } else {
        session.main.lsp()
    };
    let started = std::time::Instant::now();
    let position = diffslicer_core::Position { line, character };
    let docs = client
        .hover(file, position, None)
        .await
        .map_err(crate::i18n::core_error)?;
    // The underline's signal: whether any server answers the spot with
    // a definition. A server that fails contributes nothing — the
    // client warns per server already — and a probe that cannot land
    // leaves the symbol un-underlined rather than souring the docs.
    let defined = match client.go_to_definition(file, position, None).await {
        Ok(definitions) => !definitions.is_empty(),
        Err(err) => {
            tracing::warn!(
                "cannot probe the definition at {}:{}:{}: {err}",
                file.display(),
                line,
                character
            );
            false
        }
    };
    tracing::debug!(
        "hover {}:{}:{} — defined={defined} in {:.1}s",
        file.display(),
        line,
        character,
        started.elapsed().as_secs_f64(),
    );
    Ok(HoverOutcome { docs, defined })
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, path::PathBuf};

    use super::super::{
        teardown_session,
        tests::{open, runtime},
    };
    use super::*;
    use crate::testutil::repo_with_branches;
    use diffslicer_core::config::LspTimeouts;

    /// A peek's file read lands the checkout's content: a staged
    /// review reads the project itself.
    #[test]
    fn a_peek_file_reads_the_file_from_the_checkout() {
        let dir = repo_with_branches();
        std::fs::write(dir.path().join("note.txt"), "hello peek").expect("write");
        let mut session = open(dir.path());
        let outcome = runtime()
            .block_on(peek_file(
                Some(&mut session),
                &ReviewTarget::WorkingTree,
                std::path::Path::new("note.txt"),
            ))
            .expect("the file reads");
        assert_eq!(outcome.path, std::path::PathBuf::from("note.txt"));
        assert_eq!(outcome.content, "hello peek");
        teardown_session(&runtime(), session);
    }

    /// A definition outside the project reads its absolute path
    /// as-is, past the checkout the root would join it under.
    #[test]
    fn a_peek_file_of_an_absolute_path_reads_where_it_stands() {
        let dir = repo_with_branches();
        let mut session = open(dir.path());
        let outside = tempfile::tempdir().expect("tempdir");
        let file = outside.path().join("stdlib.py");
        std::fs::write(&file, "def uuid(): pass").expect("write");
        let outcome = runtime()
            .block_on(peek_file(
                Some(&mut session),
                &ReviewTarget::WorkingTree,
                &file,
            ))
            .expect("the outside file reads");
        assert_eq!(outcome.path, file);
        assert_eq!(outcome.content, "def uuid(): pass");
        teardown_session(&runtime(), session);
    }

    /// A branch review's peek reads the worktree — the checkout the
    /// branch's servers stand on — not the main repo.
    #[test]
    fn a_branch_peek_file_reads_the_worktree_checkout() {
        let dir = repo_with_branches();
        let mut session = open(dir.path());
        std::fs::write(session.worktree.join("wt.txt"), "worktree side").expect("write");
        let outcome = runtime()
            .block_on(peek_file(
                Some(&mut session),
                &ReviewTarget::Branch {
                    branch: "feature".to_owned(),
                },
                std::path::Path::new("wt.txt"),
            ))
            .expect("the file reads");
        assert_eq!(outcome.content, "worktree side");
        teardown_session(&runtime(), session);
    }

    /// A missing file fails the read with its path named — the sheet
    /// shows the message rather than an empty pane.
    #[test]
    fn a_peek_file_of_a_missing_file_fails_by_name() {
        let dir = repo_with_branches();
        let mut session = open(dir.path());
        let err = runtime()
            .block_on(peek_file(
                Some(&mut session),
                &ReviewTarget::WorkingTree,
                std::path::Path::new("gone.txt"),
            ))
            .expect_err("a missing file cannot read");
        assert!(err.contains("gone.txt"), "{err}");
        teardown_session(&runtime(), session);
    }

    /// Without configured language servers the query answers empty —
    /// no error: an unconfigured project simply has nothing to jump
    /// to, and the sheet's toast carries the emptiness.
    #[test]
    fn a_peek_without_matching_servers_answers_empty() {
        let dir = repo_with_branches();
        let mut session = open(dir.path());
        let outcome = runtime()
            .block_on(peek(
                Some(&mut session),
                &ReviewTarget::WorkingTree,
                std::path::Path::new("note.txt"),
                0,
                0,
            ))
            .expect("an unconfigured project answers");
        assert!(
            outcome.locations.is_empty(),
            "no language server answers the spot"
        );
        teardown_session(&runtime(), session);
    }

    /// The click's own spot drops out of the answer: a server asking
    /// for the definition of a name that is one answers with the
    /// declaration — a location saying nothing new about where to
    /// travel. Ranges away from the click ride, on any file.
    #[test]
    fn a_locations_own_spot_drops_out_of_the_answer() {
        use std::{path::Path, str::FromStr as _};

        use diffslicer_core::{Position, Range, Uri};

        let client = LSPClient::new(HashMap::new(), LspTimeouts::default(), Path::new("/proj"));
        let uri = Uri::from_str("file:///proj/src/main.rs").expect("the uri");
        let definition = |start: u32, end: u32| Definition {
            server: "fake".to_owned(),
            uri: uri.clone(),
            range: Range {
                start: Position {
                    line: 3,
                    character: start,
                },
                end: Position {
                    line: 3,
                    character: end,
                },
            },
            name: None,
            kind: None,
        };
        let file = Path::new("src/main.rs");

        // The click at (3, 5) stands inside 4..8 — the spot itself,
        // gone. The range's own ends hold the click: boundaries count.
        assert!(
            peek_locations(&client, vec![definition(4, 8)], file, 3, 5, true)
                .0
                .is_empty(),
            "the click's own spot drops"
        );
        assert!(
            peek_locations(&client, vec![definition(5, 8)], file, 3, 5, true)
                .0
                .is_empty(),
            "the range's start end holds the click"
        );
        assert!(
            peek_locations(&client, vec![definition(4, 5)], file, 3, 5, true)
                .0
                .is_empty(),
            "the range's end end holds the click"
        );

        // A range holding neither end of the click: a real destination,
        // with its one-based display line. Nothing points outside.
        let (elsewhere, outside) =
            peek_locations(&client, vec![definition(20, 24)], file, 3, 5, true);
        assert!(!outside, "the answer holds nothing outside the project");
        assert_eq!(elsewhere.len(), 1);
        assert_eq!(elsewhere[0].path, PathBuf::from("src/main.rs"));
        assert_eq!(elsewhere[0].line, 4);
        assert_eq!(elsewhere[0].range, Some((3, 20, 3, 24)));

        // Same numbers, a different file: never the click's own spot.
        let lib = Uri::from_str("file:///proj/src/lib.rs").expect("the uri");
        let other = Definition {
            uri: lib,
            ..definition(4, 8)
        };
        let (rides, outside) = peek_locations(&client, vec![other], file, 3, 5, true);
        assert!(!outside);
        assert_eq!(rides.len(), 1);
        assert_eq!(rides[0].path, PathBuf::from("src/lib.rs"));

        // Another line entirely: the click's own spot is line-specific.
        let (other_line, _) = peek_locations(&client, vec![definition(4, 8)], file, 4, 5, true);
        assert_eq!(other_line.len(), 1);
    }

    /// A server answering both the click's own spot and a real
    /// destination: the self-location drops, the destination rides —
    /// the picker carries the traveler onward.
    #[test]
    fn a_self_answer_beside_a_destination_keeps_the_destination() {
        use std::{path::Path, str::FromStr as _};

        use diffslicer_core::{Position, Range, Uri};

        let client = LSPClient::new(HashMap::new(), LspTimeouts::default(), Path::new("/proj"));
        let uri = Uri::from_str("file:///proj/src/main.rs").expect("the uri");
        let self_hit = Definition {
            server: "fake".to_owned(),
            uri: uri.clone(),
            range: Range {
                start: Position {
                    line: 3,
                    character: 4,
                },
                end: Position {
                    line: 3,
                    character: 8,
                },
            },
            name: None,
            kind: None,
        };
        let destination = Definition {
            server: "fake".to_owned(),
            uri,
            range: Range {
                start: Position {
                    line: 40,
                    character: 0,
                },
                end: Position {
                    line: 40,
                    character: 3,
                },
            },
            name: None,
            kind: None,
        };
        let file = Path::new("src/main.rs");
        let (locations, outside) =
            peek_locations(&client, vec![self_hit, destination], file, 3, 5, true);
        assert!(!outside, "both answers stand inside the project");
        assert_eq!(locations.len(), 1, "only the destination rides");
        assert_eq!(locations[0].line, 41);
    }

    /// A definition outside the project — the standard library's
    /// `UUID`, say — rides as its absolute path, so the sheet opens
    /// the file where it stands, and the flag still stands: a symbol
    /// defined outside never falls back to a references search. With
    /// `allow_outside` off (the references query), it drops instead.
    #[test]
    fn a_definition_outside_the_project_rides_as_its_absolute_path() {
        use std::{path::Path, str::FromStr as _};

        use diffslicer_core::{Position, Range, Uri};

        let client = LSPClient::new(HashMap::new(), LspTimeouts::default(), Path::new("/proj"));
        let stdlib = Uri::from_str("file:///usr/lib/python3.11/uuid.py").expect("the uri");
        let definition = Definition {
            server: "fake".to_owned(),
            uri: stdlib,
            range: Range {
                start: Position {
                    line: 299,
                    character: 0,
                },
                end: Position {
                    line: 299,
                    character: 4,
                },
            },
            name: None,
            kind: None,
        };
        let file = Path::new("app.py");
        let (locations, outside) =
            peek_locations(&client, vec![definition.clone()], file, 10, 4, true);
        assert!(outside, "the answer holds the project's edge");
        assert_eq!(locations.len(), 1, "the outside definition rides");
        assert_eq!(
            locations[0].path,
            PathBuf::from("/usr/lib/python3.11/uuid.py")
        );
        assert_eq!(locations[0].line, 300);

        // The references query keeps outside hits out.
        let (locations, outside) =
            peek_locations(&client, vec![definition.clone()], file, 10, 4, false);
        assert!(outside);
        assert!(locations.is_empty(), "references stay in-project");

        // Beside a destination inside the project: both ride, the flag
        // still stands — the picker carries the traveler onward.
        let inside = Uri::from_str("file:///proj/app.py").expect("the uri");
        let destination = Definition {
            uri: inside,
            ..definition.clone()
        };
        let (locations, outside) =
            peek_locations(&client, vec![definition, destination], file, 10, 4, true);
        assert!(outside);
        assert_eq!(locations.len(), 2);
        assert_eq!(
            locations[0].path,
            PathBuf::from("/usr/lib/python3.11/uuid.py")
        );
        assert_eq!(locations[1].path, PathBuf::from("app.py"));
    }

    /// Clicking the outside definition itself: its location drops as
    /// the click's own spot, but the flag still stands — so the query
    /// stops there instead of listing references for it.
    #[test]
    fn an_outside_definition_on_the_click_itself_still_flags() {
        use std::{path::Path, str::FromStr as _};

        use diffslicer_core::{Position, Range, Uri};

        let client = LSPClient::new(HashMap::new(), LspTimeouts::default(), Path::new("/proj"));
        let stdlib = Uri::from_str("file:///usr/lib/python3.11/uuid.py").expect("the uri");
        let definition = Definition {
            server: "fake".to_owned(),
            uri: stdlib,
            range: Range {
                start: Position {
                    line: 299,
                    character: 0,
                },
                end: Position {
                    line: 299,
                    character: 4,
                },
            },
            name: None,
            kind: None,
        };
        let (locations, outside) = peek_locations(
            &client,
            vec![definition],
            Path::new("/usr/lib/python3.11/uuid.py"),
            299,
            2,
            true,
        );
        assert!(outside);
        assert!(locations.is_empty(), "the click's own spot drops");
    }

    /// The preview window: the hit's own line with two above and two
    /// below — clamped to the file's edges, so a hit near the top or
    /// the bottom still shows the lines the checkout holds around it.
    #[test]
    fn the_preview_window_holds_the_lines_around_a_hit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("a.rs");
        std::fs::write(&file, "one\ntwo\nthree\nfour\nfive\nsix\nseven\n").expect("write");

        // Mid-file: two above, the hit, two below — the hit marked.
        let mid = runtime()
            .block_on(peek_context(&file, 4))
            .expect("the window");
        assert_eq!(mid.lines, ["two", "three", "four", "five", "six"]);
        assert_eq!(mid.index, 2, "the hit's own line sits mid-window");

        // The first line: the window clamps to the top — nothing above,
        // the hit still marked at its head.
        let top = runtime()
            .block_on(peek_context(&file, 1))
            .expect("the window");
        assert_eq!(top.lines, ["one", "two", "three", "four", "five"]);
        assert_eq!(top.index, 0);

        // The last line: the window clamps to the bottom.
        let bottom = runtime()
            .block_on(peek_context(&file, 7))
            .expect("the window");
        assert_eq!(bottom.lines, ["five", "six", "seven"]);
        assert_eq!(bottom.index, 2);

        // A hit past the file's end: the tail shows, but the hit itself
        // stands in no line of it — nothing marks the window.
        let past = runtime()
            .block_on(peek_context(&file, 99))
            .expect("the window");
        assert_eq!(past.lines, ["seven"]);
        assert!(
            past.index >= past.lines.len(),
            "no line of the window stands on the hit"
        );
    }

    /// An unreadable file leaves the preview bare — the row stands
    /// without one rather than the query failing over it.
    #[test]
    fn an_unreadable_file_leaves_the_preview_bare() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(
            runtime()
                .block_on(peek_context(&dir.path().join("gone.rs"), 3))
                .is_none()
        );

        let empty = dir.path().join("empty.rs");
        std::fs::write(&empty, "").expect("write");
        assert!(runtime().block_on(peek_context(&empty, 1)).is_none());
    }

    /// Every location rides its own file's preview: the window reads
    /// from the root the sheet opens at — repo-relative path and all,
    /// an absolute path past the root — and a file the root does not
    /// hold leaves its row bare.
    #[test]
    fn every_location_rides_its_own_files_preview() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("src")).expect("mkdir");
        std::fs::write(dir.path().join("src/a.rs"), "a1\na2\na3\na4\na5\na6\na7\n").expect("write");
        std::fs::write(dir.path().join("src/b.rs"), "b1\nb2\nb3\nb4\nb5\nb6\nb7\n").expect("write");
        // A definition outside the root: its absolute path reads as-is.
        let outside = tempfile::tempdir().expect("tempdir");
        let outside_file = outside.path().join("stdlib.py");
        std::fs::write(&outside_file, "s1\ns2\ns3\ns4\ns5\n").expect("write");
        let mut locations = vec![
            PeekLocation {
                path: PathBuf::from("src/a.rs"),
                line: 4,
                name: None,
                range: None,
                context: None,
            },
            PeekLocation {
                path: PathBuf::from("src/b.rs"),
                line: 2,
                name: None,
                range: None,
                context: None,
            },
            PeekLocation {
                path: outside_file,
                line: 3,
                name: None,
                range: None,
                context: None,
            },
            PeekLocation {
                path: PathBuf::from("src/gone.rs"),
                line: 3,
                name: None,
                range: None,
                context: None,
            },
        ];
        runtime().block_on(attach_peek_context(dir.path(), &mut locations));

        let a = locations[0].context.as_ref().expect("a's preview");
        assert_eq!(a.lines, ["a2", "a3", "a4", "a5", "a6"]);
        assert_eq!(a.index, 2);
        // A hit near the top: the window clamps, its line still marked.
        let b = locations[1].context.as_ref().expect("b's preview");
        assert_eq!(b.lines, ["b1", "b2", "b3", "b4", "b5"]);
        assert_eq!(b.index, 1);
        let s = locations[2].context.as_ref().expect("the outside preview");
        assert_eq!(s.lines, ["s1", "s2", "s3", "s4", "s5"]);
        assert_eq!(s.index, 2);
        // The missing file: the row stands bare.
        assert!(locations[3].context.is_none());
    }

    /// A peek with no project open fails — the worker only peeks at
    /// what it holds.
    #[test]
    fn a_peek_without_a_project_fails() {
        let err = runtime()
            .block_on(peek(
                None,
                &ReviewTarget::WorkingTree,
                std::path::Path::new("a.rs"),
                0,
                0,
            ))
            .expect_err("no project");
        assert_eq!(err, "no project is open");
        let err = runtime()
            .block_on(peek_file(
                None,
                &ReviewTarget::WorkingTree,
                std::path::Path::new("a.rs"),
            ))
            .expect_err("no project");
        assert_eq!(err, "no project is open");
    }

    /// A hover with no project open fails — the worker only reads the
    /// checkout it holds.
    #[test]
    fn a_hover_without_a_project_fails() {
        let err = runtime()
            .block_on(hover(
                None,
                &ReviewTarget::WorkingTree,
                std::path::Path::new("a.rs"),
                0,
                0,
            ))
            .expect_err("no project");
        assert_eq!(err, "no project is open");
    }

    /// Without configured language servers a hover answers nothing —
    /// no error: an unconfigured project simply has no docs to read
    /// and no definition to know of, the hover card stays closed over
    /// the emptiness, and no symbol underlines.
    #[test]
    fn a_hover_without_matching_servers_answers_nothing() {
        let dir = repo_with_branches();
        let mut session = open(dir.path());
        let probe = runtime()
            .block_on(hover(
                Some(&mut session),
                &ReviewTarget::WorkingTree,
                std::path::Path::new("note.txt"),
                0,
                0,
            ))
            .expect("an unconfigured project answers");
        assert!(probe.docs.is_none(), "no language server answers the spot");
        assert!(
            !probe.defined,
            "no language server knows a definition either"
        );
        teardown_session(&runtime(), session);
    }
}
