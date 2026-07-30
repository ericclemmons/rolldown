use std::borrow::Cow;

/// The file-set predicate of a single `import.meta.glob(...)` call, kept alive after the build so
/// the `hotUpdate` hook can answer "would this path have been part of that call's result?" without
/// re-walking the filesystem.
///
/// Every field mirrors an input of the build-time walk in [`crate::utils::GlobImportVisit`], and
/// [`GlobMatcher::matches`] replays that walk's accept/reject decision for one path. Keeping the
/// two in lockstep is the point: a matcher laxer than the walk re-runs modules whose glob output
/// cannot have changed, and a stricter one silently drops updates.
///
/// See `internal-docs/import-meta-glob/design.md`.
#[derive(Debug)]
pub struct GlobMatcher {
  /// The directory `walkdir` was rooted at (`GlobImportVisit::get_common_base`). Original case —
  /// the walk itself is never case-folded, only the glob comparison is.
  walk_root: String,
  /// `(static prefix, pattern)` pairs, split exactly the way `PathWithGlob` splits them: the
  /// prefix is stripped off the candidate and the pattern is matched against the remainder.
  positive: Vec<(String, String)>,
  negated: Vec<(String, String)>,
  /// `true` when the walk kept dotfiles and `node_modules`.
  exhaustive: bool,
  case_sensitive: bool,
}

impl GlobMatcher {
  pub fn new(
    walk_root: String,
    positive: Vec<(String, String)>,
    negated: Vec<(String, String)>,
    exhaustive: bool,
    case_sensitive: bool,
  ) -> Self {
    Self { walk_root, positive, negated, exhaustive, case_sensitive }
  }

  /// Whether `file` (a slash-normalized absolute path) belongs to this call's result set.
  pub fn matches(&self, file: &str) -> bool {
    // Outside the walk root the walk never looked, so the glob cannot have matched it — this also
    // keeps the common case (an unrelated edit elsewhere in the project) to one prefix compare.
    let Some(relative) = strip_dir_prefix(file, &self.walk_root) else {
      return false;
    };

    // Mirrors the walk's `filter_entry`: dot entries and `node_modules` are pruned below the root,
    // while the root itself is exempt (hence testing only the relative segments).
    if !self.exhaustive && relative.split('/').any(is_pruned_segment) {
      return false;
    }

    let file = self.fold(file);
    let matches_rule = |(prefix, glob): &(String, String)| {
      let prefix = self.fold(prefix);
      let glob = self.fold(glob);
      (*file).strip_prefix(&*prefix).is_some_and(|rest| fast_glob::glob_match(&*glob, rest))
    };
    !self.negated.iter().any(matches_rule) && self.positive.iter().any(matches_rule)
  }

  /// Whether `path` is a directory the call's result set is derived from — one of the static glob
  /// prefixes, or an ancestor of one.
  ///
  /// Creating or removing such a directory changes the result set without touching any matched
  /// file, and it is the only signal available while the prefix itself does not exist yet (see
  /// `nearest_existing_ancestor` in [`crate::utils`]).
  pub fn touches_base(&self, path: &str) -> bool {
    self.positive.iter().any(|(prefix, _)| is_at_or_above(path, prefix))
  }

  /// Whether a file created inside the directory `dir` could join the result set — i.e. the walk
  /// would descend into it and at least one pattern reaches deeper than its own directory.
  ///
  /// A newly created directory is not watched yet (its parent is), so nothing inside it will ever
  /// produce an event on its own. Claiming the module for the directory's *own* event is what makes
  /// the next round re-walk, pick up whatever already landed inside, and register it.
  ///
  /// Only meaningful for a path that is currently a directory — the caller checks that, which is
  /// what keeps a plain non-matching file from invalidating anything.
  pub fn may_gain_matches_below(&self, dir: &str) -> bool {
    let Some(relative) = strip_dir_prefix(dir, &self.walk_root) else {
      return false;
    };
    if !self.exhaustive && relative.split('/').any(is_pruned_segment) {
      return false;
    }
    // `strip_dir_prefix` rejects `dir == prefix`: a directory that *is* a glob's own base is
    // already `touches_base`'s business.
    self
      .positive
      .iter()
      .any(|(prefix, glob)| is_multi_segment(glob) && strip_dir_prefix(dir, prefix).is_some())
  }

  /// `fast_glob` has no case-insensitive flag, so `caseSensitive: false` is approximated by
  /// lowercasing both sides — the same approximation, and the same ASCII-only caveat, as the
  /// build-time walk.
  fn fold<'a>(&self, path: &'a str) -> Cow<'a, str> {
    if self.case_sensitive { Cow::Borrowed(path) } else { Cow::Owned(path.to_lowercase()) }
  }
}

/// `file`'s path relative to `dir`, or `None` when `file` does not live under `dir`. Compares on
/// separator boundaries, so `/a/bc.js` is not read as living inside `/a/b`.
fn strip_dir_prefix<'a>(file: &'a str, dir: &str) -> Option<&'a str> {
  let rest = file.strip_prefix(dir)?;
  // `get_common_base` returns a path without a trailing separator, except at a filesystem root
  // (`/`, `C:/`) where the separator is part of the path.
  if dir.ends_with('/') { Some(rest) } else { rest.strip_prefix('/') }
}

/// Whether `path` is `candidate` itself or one of its ancestor directories.
fn is_at_or_above(path: &str, candidate: &str) -> bool {
  candidate.strip_prefix(path).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn is_pruned_segment(segment: &str) -> bool {
  segment.starts_with('.') || segment == "node_modules"
}

/// Whether a pattern can match a path deeper than the directory it is anchored at. The pattern keeps
/// the separator that anchors it, so a single-segment pattern like `/*.js` has no other one.
fn is_multi_segment(pattern: &str) -> bool {
  pattern.trim_start_matches('/').contains('/') || pattern.contains("**")
}

#[cfg(test)]
mod tests {
  use super::GlobMatcher;

  /// Splits an absolute glob the way `PathWithGlob` does: at the last separator before the first
  /// glob metacharacter, with that separator kept on the pattern side.
  fn split(glob: &str) -> (String, String) {
    let first_meta = glob.find(['*', '?', '[', '{', '\\']).unwrap_or(glob.len());
    let at = glob[..first_meta].rfind('/').expect("test globs are absolute");
    (glob[..at].to_string(), glob[at..].to_string())
  }

  fn matcher_with(
    walk_root: &str,
    positive: &[&str],
    negated: &[&str],
    exhaustive: bool,
    case_sensitive: bool,
  ) -> GlobMatcher {
    GlobMatcher::new(
      walk_root.to_string(),
      positive.iter().copied().map(split).collect(),
      negated.iter().copied().map(split).collect(),
      exhaustive,
      case_sensitive,
    )
  }

  fn matcher(walk_root: &str, positive: &[&str], negated: &[&str]) -> GlobMatcher {
    matcher_with(walk_root, positive, negated, false, true)
  }

  #[test]
  fn matches_a_single_level_pattern() {
    let m = matcher("/p/src/pages", &["/p/src/pages/*.js"], &[]);
    assert!(m.matches("/p/src/pages/a.js"));
    assert!(!m.matches("/p/src/pages/a.ts"));
    // `*` does not cross a separator, and the sibling directory is outside the walk root.
    assert!(!m.matches("/p/src/pages/nested/a.js"));
    assert!(!m.matches("/p/src/main.js"));
  }

  #[test]
  fn rejects_paths_outside_the_walk_root_even_on_a_shared_string_prefix() {
    let m = matcher("/p/src/pages", &["/p/src/pages/*.js"], &[]);
    assert!(!m.matches("/p/src/pages-legacy/a.js"));
  }

  #[test]
  fn matches_a_globstar_pattern_across_levels() {
    let m = matcher("/p/src/pages", &["/p/src/pages/**/*.js"], &[]);
    assert!(m.matches("/p/src/pages/a.js"));
    assert!(m.matches("/p/src/pages/nested/deep/a.js"));
    assert!(!m.matches("/p/src/pages/nested/a.css"));
  }

  #[test]
  fn honors_negated_patterns() {
    let m = matcher("/p/src/pages", &["/p/src/pages/*.js"], &["/p/src/pages/*.test.js"]);
    assert!(m.matches("/p/src/pages/a.js"));
    assert!(!m.matches("/p/src/pages/a.test.js"));
  }

  #[test]
  fn requires_a_positive_hit() {
    // Only negated globs: the build-time walk yields nothing, so neither may the matcher.
    let m = matcher("/p/src", &[], &["/p/src/*.js"]);
    assert!(!m.matches("/p/src/a.js"));
    assert!(!m.matches("/p/src/b.ts"));
  }

  #[test]
  fn prunes_dot_and_node_modules_segments_below_the_walk_root() {
    let m = matcher("/p/src", &["/p/src/**/*.js"], &[]);
    assert!(m.matches("/p/src/a.js"));
    assert!(!m.matches("/p/src/.cache/a.js"));
    assert!(!m.matches("/p/src/.hidden.js"));
    assert!(!m.matches("/p/src/node_modules/dep/a.js"));
    // A dot segment inside the walk root is part of the root, not something the walk pruned.
    let m = matcher("/p/.storybook", &["/p/.storybook/*.js"], &[]);
    assert!(m.matches("/p/.storybook/a.js"));
  }

  #[test]
  fn exhaustive_keeps_dot_and_node_modules_segments() {
    let m = matcher_with("/p/src", &["/p/src/**/*.js"], &[], true, true);
    assert!(m.matches("/p/src/.cache/a.js"));
    assert!(m.matches("/p/src/node_modules/dep/a.js"));
  }

  #[test]
  fn folds_case_when_case_sensitive_is_off() {
    let sensitive = matcher_with("/p/src", &["/p/src/*.JS"], &[], false, true);
    assert!(!sensitive.matches("/p/src/a.js"));

    let insensitive = matcher_with("/p/src", &["/p/src/*.JS"], &[], false, false);
    assert!(insensitive.matches("/p/src/a.js"));
  }

  #[test]
  fn touches_base_covers_the_prefix_and_its_ancestors() {
    let m = matcher("/p/src", &["/p/src/pages/*.js", "/p/src/layouts/*.js"], &[]);
    assert!(m.touches_base("/p/src/pages"));
    assert!(m.touches_base("/p/src/layouts"));
    assert!(m.touches_base("/p/src"));
    assert!(m.touches_base("/p"));
    // Not on the path to any prefix.
    assert!(!m.touches_base("/p/src/pages/a.js"));
    assert!(!m.touches_base("/p/src/pages-legacy"));
    assert!(!m.touches_base("/other"));
  }

  #[test]
  fn may_gain_matches_below_only_for_patterns_that_reach_deeper() {
    let single = matcher("/p/src/pages", &["/p/src/pages/*.js"], &[]);
    // `*.js` can never match below `pages/`, so a new subdirectory changes nothing.
    assert!(!single.may_gain_matches_below("/p/src/pages/sub"));

    let deep = matcher("/p/src/pages", &["/p/src/pages/**/*.js"], &[]);
    assert!(deep.may_gain_matches_below("/p/src/pages/sub"));
    assert!(deep.may_gain_matches_below("/p/src/pages/sub/deeper"));
    // The base itself is `touches_base`'s job, and anything outside the walk root is irrelevant.
    assert!(!deep.may_gain_matches_below("/p/src/pages"));
    assert!(!deep.may_gain_matches_below("/p/src/other"));
    // Pruned directories are not descended into, so they cannot contribute either.
    assert!(!deep.may_gain_matches_below("/p/src/pages/.cache"));
    assert!(!deep.may_gain_matches_below("/p/src/pages/node_modules"));

    // A pattern spanning segments without a globstar counts too.
    let two = matcher("/p/src/pages", &["/p/src/pages/*/index.js"], &[]);
    assert!(two.may_gain_matches_below("/p/src/pages/sub"));
  }
}
