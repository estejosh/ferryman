//! Fleet guard: the RULES.md mistakes Josh keeps correcting by hand, refused in code
//! instead of by convention, so every engine gets the same answer regardless of which
//! agent or which hook is or is not installed on its machine.
//!
//! This module holds pure, engine-neutral checks. [`crate::handin::accept`] is the one
//! chokepoint every hand-in passes through before it reaches a shared checkout, so it
//! calls these before applying a patch and before pushing. The same logic is mirrored
//! (not imported — Hookify rules run outside this binary) as a Claude Code hook under
//! `hooks/fleet-guard/`, kept beside this module so the two are reviewed together.

/// Whether `message` (a commit message, or a whole patch body) carries a trailer or
/// credit line naming an AI author. RULES.md: "No Co-Authored-By or AI trailers on
/// commits."
#[must_use]
pub fn ai_trailer(message: &str) -> Option<&'static str> {
    let text = message.to_ascii_lowercase();
    const NEEDLES: &[&str] = &["co-authored-by:", "generated with [claude", "generated with claude", "noreply@anthropic.com"];
    NEEDLES
        .iter()
        .any(|needle| text.contains(needle))
        .then_some("no Co-Authored-By or AI trailers on commits (RULES.md)")
}

/// Whether `url` (a git remote URL) names GitHub. RULES.md: "Git: Forgejo first ...
/// push only there ... Never push to GitHub." A relay copies every branch across on its
/// own; nothing here ever pushes there directly.
#[must_use]
pub fn is_github(url: &str) -> bool {
    let url = url.to_ascii_lowercase();
    url.contains("github.com") || url.contains("github:")
}

/// Whether pushing to a remote named `remote` whose URL is `url` is refused.
#[must_use]
pub fn refuse_push(remote: &str, url: &str) -> Option<String> {
    if remote.eq_ignore_ascii_case("github") || is_github(url) {
        Some(format!(
            "refusing to push to '{remote}' ({url}): push only to Forgejo (origin); a relay \
             copies every branch and tag across within a minute or two (RULES.md)"
        ))
    } else {
        None
    }
}

/// Files a hand-in touched that fall outside the order's own declared work copy: a path
/// traversal, a write into a history/audit folder no worker writes into directly
/// (`_project`, `_history`), or (reusing [`crate::overlap::outside`], the existing
/// declared-`touches` check, rather than a second copy of glob matching) a file no
/// declared glob covers.
#[must_use]
pub fn out_of_scope<'a>(changed: &'a [String], touches: &[String]) -> Vec<&'a str> {
    let stray: std::collections::HashSet<String> =
        crate::overlap::outside(touches, changed).into_iter().collect();
    changed
        .iter()
        .filter(|f| {
            let suspect = f.split(['/', '\\']).any(|part| {
                part == ".."
                    || part.eq_ignore_ascii_case("_project")
                    || part.eq_ignore_ascii_case("_history")
            });
            suspect || stray.contains(f.as_str())
        })
        .map(String::as_str)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_co_authored_by_trailer_is_caught() {
        assert!(ai_trailer("fix thing\n\nCo-Authored-By: Claude <noreply@anthropic.com>").is_some());
    }

    #[test]
    fn generated_with_claude_is_caught_case_insensitively() {
        assert!(ai_trailer("fix thing\n\n🤖 Generated with [Claude Code]").is_some());
    }

    #[test]
    fn an_ordinary_message_passes() {
        assert!(ai_trailer("fix the parser for empty input").is_none());
    }

    #[test]
    fn github_dot_com_is_refused() {
        assert!(refuse_push("origin", "https://github.com/estejosh/ferryman.git").is_some());
    }

    #[test]
    fn a_remote_literally_named_github_is_refused_even_with_another_host() {
        assert!(refuse_push("github", "git@example.internal:estejosh/ferryman.git").is_some());
    }

    #[test]
    fn forgejo_origin_is_allowed() {
        assert!(refuse_push("origin", "forgejo:estejosh/ferryman.git").is_none());
    }

    #[test]
    fn a_history_folder_write_is_out_of_scope() {
        let changed = vec!["_project/_history/order-1/note.txt".to_string()];
        assert_eq!(out_of_scope(&changed, &["order-1/**".to_string()]), vec!["_project/_history/order-1/note.txt"]);
    }

    #[test]
    fn a_path_traversal_is_out_of_scope_even_if_it_matches_a_glob() {
        let changed = vec!["order-1/../../../etc/passwd".to_string()];
        assert_eq!(out_of_scope(&changed, &["**".to_string()]), vec!["order-1/../../../etc/passwd"]);
    }

    #[test]
    fn a_file_inside_the_declared_touches_is_in_scope() {
        let changed = vec!["order-1/src/lib.rs".to_string()];
        assert!(out_of_scope(&changed, &["order-1/**".to_string()]).is_empty());
    }
}
