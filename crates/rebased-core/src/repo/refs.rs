//! Parsing of `for-each-ref`, `remote -v` and `stash list` output (ports of
//! the corresponding parts of the reference `src/git/repository.ts`).

use std::collections::HashSet;

use rebased_types::{Ref, RefType, Remote, Stash};

/// Parses `git for-each-ref` output produced with the reference format
/// (fields NUL-joined: refname, objectname, *objectname, upstream:short,
/// upstream:track,nobracket, committerdate:unix, HEAD, creatordate:unix).
///
/// `favorites` marks refs whose full name is a favorite branch of the
/// repository. `refs/remotes/*/HEAD` pseudo-refs are skipped.
pub fn parse_for_each_ref(favorites: &HashSet<String>, out: &str) -> Vec<Ref> {
    let mut refs = Vec::new();
    for line in out.split('\n') {
        if line.is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('\0').collect();
        if f.len() < 8 {
            continue;
        }
        let (full_name, object_name, peeled, upstream, track, cdate, head_mark, creator_date) =
            (f[0], f[1], f[2], f[3], f[4], f[5], f[6], f[7]);
        // Skip the remote's HEAD symref expansion (e.g. refs/remotes/origin/HEAD).
        if full_name.starts_with("refs/remotes/") && full_name.ends_with("/HEAD") {
            continue;
        }
        // Annotated tags report the peeled commit hash; tags keep pointing at
        // the tag object otherwise.
        let hash = if peeled.is_empty() {
            object_name
        } else {
            peeled
        };
        let cdate: i64 = cdate.parse().unwrap_or(0);
        let creator_date: i64 = creator_date.parse().unwrap_or(0);
        if let Some(name) = full_name.strip_prefix("refs/heads/") {
            let (ahead, behind) = parse_track(track);
            refs.push(Ref {
                full_name: full_name.to_string(),
                name: name.to_string(),
                ref_type: RefType::Local,
                hash: hash.to_string(),
                upstream: upstream_option(upstream),
                upstream_gone: Some(track == "gone"),
                ahead: Some(ahead),
                behind: Some(behind),
                remote: None,
                current: Some(head_mark == "*"),
                date: Some(if cdate != 0 { cdate } else { creator_date }),
                favorite: Some(favorites.contains(full_name)),
                root: None,
            });
        } else if let Some(name) = full_name.strip_prefix("refs/remotes/") {
            refs.push(Ref {
                full_name: full_name.to_string(),
                name: name.to_string(),
                ref_type: RefType::Remote,
                hash: hash.to_string(),
                upstream: None,
                upstream_gone: None,
                ahead: None,
                behind: None,
                remote: Some(name.split('/').next().unwrap_or(name).to_string()),
                current: None,
                date: Some(if cdate != 0 { cdate } else { creator_date }),
                favorite: Some(favorites.contains(full_name)),
                root: None,
            });
        } else {
            refs.push(Ref {
                full_name: full_name.to_string(),
                name: full_name
                    .strip_prefix("refs/tags/")
                    .unwrap_or(full_name)
                    .to_string(),
                ref_type: RefType::Tag,
                hash: hash.to_string(),
                upstream: None,
                upstream_gone: None,
                ahead: None,
                behind: None,
                remote: None,
                current: None,
                // Tags: creator date first (annotated tag date).
                date: Some(if creator_date != 0 { creator_date } else { cdate }),
                favorite: Some(favorites.contains(full_name)),
                root: None,
            });
        }
    }
    refs
}

/// Extracts `ahead N` / `behind N` counts from an `upstream:track,nobracket`
/// value (`"ahead 2"`, `"behind 3, ahead 1"`, `"gone"`, `""`).
fn parse_track(track: &str) -> (u32, u32) {
    let mut ahead = 0;
    let mut behind = 0;
    let tokens: Vec<&str> = track.split(',').map(str::trim).collect();
    for tok in tokens {
        if let Some(rest) = tok.strip_prefix("ahead ") {
            ahead = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = tok.strip_prefix("behind ") {
            behind = rest.trim().parse().unwrap_or(0);
        }
    }
    (ahead, behind)
}

fn upstream_option(upstream: &str) -> Option<String> {
    if upstream.is_empty() {
        None
    } else {
        Some(upstream.to_string())
    }
}

/// Parses `git remote -v` output (one `name<TAB>url (fetch|push)` line per
/// URL, two lines per remote by default).
pub fn parse_remotes(out: &str) -> Vec<Remote> {
    let mut order: Vec<String> = Vec::new();
    let mut map: std::collections::HashMap<String, Remote> =
        std::collections::HashMap::new();
    for line in out.split('\n') {
        let Some((head, kind)) = strip_url_kind(line) else {
            continue;
        };
        let mut tokens = head.split_whitespace();
        let Some(name) = tokens.next() else { continue };
        // The URL is everything between the name and the "(fetch|push)" tail
        // — it may contain spaces.
        let url: String = tokens.collect::<Vec<_>>().join(" ");
        let entry = map
            .entry(name.to_string())
            .or_insert_with(|| {
                order.push(name.to_string());
                Remote {
                    name: name.to_string(),
                    fetch_url: String::new(),
                    push_url: String::new(),
                }
            });
        if kind == "fetch" {
            entry.fetch_url = url;
        } else {
            entry.push_url = url;
        }
    }
    order
        .into_iter()
        .filter_map(|name| map.remove(&name))
        .collect()
}

/// Strips a trailing `(fetch)` / `(push)` marker, returning the head and the
/// kind. Lines without the marker (or without a URL) are ignored.
fn strip_url_kind(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_end();
    for kind in ["fetch", "push"] {
        let suffix = format!(" ({kind})");
        if let Some(head) = trimmed.strip_suffix(&suffix) {
            return Some((head.trim_end(), kind));
        }
    }
    None
}

/// Parses `git stash list --format=%gd%x00%H%x00%gs%x00%ct%x01` output.
pub fn parse_stashes(out: &str) -> Vec<Stash> {
    out.split('\u{1}')
        .map(|s| s.strip_prefix('\n').unwrap_or(s))
        .filter(|s| !s.is_empty())
        .enumerate()
        .map(|(i, rec)| {
            let f: Vec<&str> = rec.split('\0').collect();
            let ref_name = f.first().copied().unwrap_or_default().to_string();
            let hash = f.get(1).copied().unwrap_or_default().to_string();
            let gs = f.get(2).copied().unwrap_or_default();
            let date: i64 = f
                .get(3)
                .and_then(|ct| ct.parse().ok())
                .unwrap_or(0);
            // "WIP on master: abc123 subject" or "On master: message".
            let (branch, message) = split_stash_subject(gs);
            Stash {
                index: i as u32,
                ref_name,
                hash,
                message,
                branch,
                date,
            }
        })
        .collect()
}

/// Splits `%gs` into `(branch, message)` when it follows the
/// `WIP on <branch>: <message>` / `On <branch>: <message>` shape.
fn split_stash_subject(gs: &str) -> (Option<String>, String) {
    let rest = gs
        .strip_prefix("WIP on ")
        .or_else(|| gs.strip_prefix("On "));
    if let Some(rest) = rest {
        if let Some(colon) = rest.find(':') {
            let branch = &rest[..colon];
            return (
                Some(branch.to_string()),
                rest[colon + 1..].trim_start().to_string(),
            );
        }
    }
    (None, gs.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn favorites(names: &[&str]) -> HashSet<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn parses_local_remote_and_tag_refs() {
        let out = format!(
            "refs/heads/master\0{h1}\0\0origin/master\0ahead 1\x001700000000\0*\x001699999999\0\n\
             refs/heads/feature\0{h1}\0\0\0gone\x001700000001\0 \x001699999998\0\n\
             refs/remotes/origin/master\0{h2}\0\0\0\x001700000002\0 \x001700000002\0\n\
             refs/remotes/origin/HEAD\0{h2}\0\0\0\x001700000002\0 \x001700000002\0\n\
             refs/tags/v1.0\0{tag}\0{h2}\0\0\x001699999900\0 \x001700000100\0\n\
             refs/tags/light\0{h1}\0\0\0\x001700000005\0 \x001700000005\0",
            h1 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            h2 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            tag = "cccccccccccccccccccccccccccccccccccccccc",
        );
        let refs = parse_for_each_ref(&favorites(&["refs/heads/master"]), &out);
        assert_eq!(refs.len(), 5, "refs/remotes/*/HEAD must be skipped");

        let master = &refs[0];
        assert_eq!(master.full_name, "refs/heads/master");
        assert_eq!(master.name, "master");
        assert_eq!(master.ref_type, RefType::Local);
        assert_eq!(master.hash, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        assert_eq!(master.upstream.as_deref(), Some("origin/master"));
        assert_eq!(master.ahead, Some(1));
        assert_eq!(master.behind, Some(0));
        assert_eq!(master.upstream_gone, Some(false));
        assert_eq!(master.current, Some(true));
        assert_eq!(master.favorite, Some(true));
        assert_eq!(master.date, Some(1700000000));

        let feature = &refs[1];
        assert_eq!(feature.current, Some(false));
        assert_eq!(feature.upstream_gone, Some(true));
        assert_eq!(feature.favorite, Some(false));

        let remote = &refs[2];
        assert_eq!(remote.name, "origin/master");
        assert_eq!(remote.ref_type, RefType::Remote);
        assert_eq!(remote.remote.as_deref(), Some("origin"));
        assert_eq!(remote.current, None);

        // Annotated tag: peeled hash wins; date is the creator date.
        let tag = &refs[3];
        assert_eq!(tag.name, "v1.0");
        assert_eq!(tag.ref_type, RefType::Tag);
        assert_eq!(tag.hash, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        assert_eq!(tag.date, Some(1700000100));
        // Lightweight tag keeps its own hash.
        assert_eq!(refs[4].hash, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    }

    #[test]
    fn parses_ahead_and_behind_counts() {
        let out = format!(
            "refs/heads/b\0{h}\0\0origin/b\0behind 3, ahead 12\x001700000000\0 \x001699999999\0",
            h = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
        let refs = parse_for_each_ref(&Default::default(), &out);
        assert_eq!(refs[0].ahead, Some(12));
        assert_eq!(refs[0].behind, Some(3));
    }

    #[test]
    fn parses_remote_v_output() {
        let out = "origin\thttps://example.com/repo.git (fetch)\n\
                   origin\thttps://example.com/repo.git (push)\n\
                   upstream\tgit@github.com:other/repo.git (fetch)\n\
                   upstream\tgit@github.com:other/repo-push.git (push)\n\
                   \n\
                   garbage line without marker";
        let remotes = parse_remotes(out);
        assert_eq!(remotes.len(), 2);
        assert_eq!(remotes[0].name, "origin");
        assert_eq!(remotes[0].fetch_url, "https://example.com/repo.git");
        assert_eq!(remotes[0].push_url, "https://example.com/repo.git");
        assert_eq!(remotes[1].name, "upstream");
        assert_eq!(remotes[1].fetch_url, "git@github.com:other/repo.git");
        assert_eq!(remotes[1].push_url, "git@github.com:other/repo-push.git");
    }

    #[test]
    fn parses_stash_list_output() {
        let h1 = "1".repeat(40);
        let h2 = "2".repeat(40);
        let h3 = "3".repeat(40);
        let out = format!(
            "stash@{{0}}\x00{h1}\0\
                   WIP on master: abc1234 start feature\x001700000000\u{1}\n\
                   stash@{{1}}\x00{h2}\0\
                   On master: custom message\x001700000001\u{1}\n\
                   stash@{{2}}\x00{h3}\0\
                   not the usual shape\x001700000002\u{1}"
        );
        let stashes = parse_stashes(&out);
        assert_eq!(stashes.len(), 3);
        assert_eq!(stashes[0].index, 0);
        assert_eq!(stashes[0].ref_name, "stash@{0}");
        assert_eq!(stashes[0].hash, h1);
        assert_eq!(stashes[0].branch.as_deref(), Some("master"));
        assert_eq!(stashes[0].message, "abc1234 start feature");
        assert_eq!(stashes[0].date, 1700000000);
        assert_eq!(stashes[1].branch.as_deref(), Some("master"));
        assert_eq!(stashes[1].message, "custom message");
        assert_eq!(stashes[2].branch, None);
        assert_eq!(stashes[2].message, "not the usual shape");
    }
}
