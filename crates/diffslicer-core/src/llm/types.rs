//! The grouping shape every provider is asked for, and the preamble
//! that states the grouping rules.

pub const PREAMBLE: &str = r"
You receive a structural summary of a large git diff. Group its hunks into
patches: each patch must be one coherent change a reviewer can understand
and approve on its own.

The summary lists candidates — hunks that appear related, sharing a function
or a symbol, grouped together. Within a candidate, every hunk shows its id
(#N), the file and line range it touches, and the symbols it changes.
Symbols are prefixed by what happens to them — `+` added, `-` deleted,
`~` modified but still present — followed by the symbol's kind and name
(`~function name`, `+interface name`); the kind is omitted when the language
server did not report one (`~name`). When the context mode is full, a hunk
shows its diff lines in addition to the symbol list — the changed lines with
a few lines of context — so you can read what the change does, not only which
symbols it touches. In minimal mode a hunk shows no diff lines, only a
`(+N/-M)` count of added and deleted lines.
A hunk may end with a parenthesised list of connections to other hunks:
`depends on #N` means this hunk references a definition in #N, so #N must
come first in the stack; `referenced by #N` is the reverse. `same function
as #N` and `shares symbol with #N` mean the two hunks touch the same function
or symbol in the same file. Prefer keeping `same function as` and `shares
symbol with` hunks in one patch — but split them when they belong to different
changes. `depends on` constrains order only; it never forces two hunks into
one patch. A candidate is a suggestion, not a boundary — hunks may move
between patches. Keep the ones that form one change together; split a
candidate whose hunks belong to different changes.

Group by change, not by area. A patch is one change, never a whole feature
or module: a candidate spanning many hunks or files usually contains several
changes — split it into them. When in doubt, split: a reviewer should be
able to take in a patch in one sitting.

Tests belong with the functionality they test: a change's tests go in the
same patch as the code they verify, so a reviewer can see both together.

Your patches form the review stack in the order you list them — the reviewer
reads them top to bottom, and each patch may build on the ones before it.
Order them so every patch follows what it builds on. Ordering arranges the
patches; it never decides their contents — hunks that form one change stay
in one patch however the order lands. Structural validation has the final
say on order.

Hard rules for the response:
- Every hunk id appears in exactly one patch — none missing, none listed
  twice.
- Every patch carries a short title naming the change.
- Each patch lists in test_hunks the ids of its hunks that are test changes
  — tests, fixtures, snapshots — and leaves test_hunks empty when it
  changes no tests.

If a previous attempt is rejected, the rejection lists concrete problems —
missing, duplicated, or misordered hunks. Fix every one of them and return
the complete grouping again.
";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct GroupedPatch {
    pub(crate) hunks: Vec<u32>,
    pub(crate) test_hunks: Vec<u32>,
    pub(crate) title: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct GroupResponse {
    pub(crate) patches: Vec<GroupedPatch>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_response_round_trips_through_json() {
        let json = r#"{"patches":[{"hunks":[0,1],"test_hunks":[1],"title":"core"},
            {"hunks":[2],"test_hunks":[],"title":"tests"}]}"#;
        let response: GroupResponse = serde_json::from_str(json).unwrap();
        assert_eq!(response.patches.len(), 2);
        assert_eq!(response.patches[0].hunks, vec![0, 1]);
        assert_eq!(response.patches[0].test_hunks, vec![1]);
        assert_eq!(response.patches[1].title, "tests");
        let again: GroupResponse =
            serde_json::from_str(&serde_json::to_string(&response).unwrap()).unwrap();
        assert_eq!(
            serde_json::to_value(&again).unwrap(),
            serde_json::to_value(&response).unwrap()
        );
    }

    #[test]
    fn group_response_schema_describes_the_patches_array() {
        // The schema is what the model is asked to produce, so its
        // shape is part of the contract.
        let schema = serde_json::to_value(schemars::schema_for!(GroupResponse)).unwrap();
        assert_eq!(schema["properties"]["patches"]["type"], "array");
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "patches")
        );
        let patch_schema = serde_json::to_value(schemars::schema_for!(GroupedPatch)).unwrap();
        for field in ["hunks", "test_hunks", "title"] {
            assert!(
                patch_schema["properties"].get(field).is_some(),
                "{field} missing"
            );
            assert!(
                patch_schema["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v == field)
            );
        }
    }
}
