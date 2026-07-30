mod matcher;
mod utils;

use std::{
  borrow::Cow,
  path::{Path, PathBuf},
};

use arcstr::ArcStr;
use oxc::ast_visit::VisitJs;
use rolldown_common::WatcherChangeKind;
use rolldown_plugin::{
  HookHotUpdateArgs, HookHotUpdateReturn, HookTransformOutput, HookTransformOutputMap, HookUsage,
  Plugin, PluginContext,
};
use rolldown_plugin_utils::parse_program;
use rolldown_utils::dashmap::FxDashMap;
use sugar_path::SugarPath as _;

use crate::matcher::GlobMatcher;

#[derive(Debug, Default)]
pub struct ViteImportGlobPlugin {
  root: Option<String>,
  sourcemap: bool,
  restore_query_extension: bool,
  /// Glob predicates per module, keyed by slash-normalized module id. The plugin instance outlives
  /// individual builds, so this survives incremental rebuilds and lets [`Plugin::hot_update`] map a
  /// created or deleted file back to the modules whose `import.meta.glob` result it belongs to.
  /// Only filled in dev mode — nothing else runs the hook.
  ///
  /// See `internal-docs/import-meta-glob/implementation.md`.
  glob_matchers: FxDashMap<ArcStr, Vec<GlobMatcher>>,
}

impl ViteImportGlobPlugin {
  pub fn new(root: Option<String>, sourcemap: bool, restore_query_extension: bool) -> Self {
    Self { root, sourcemap, restore_query_extension, glob_matchers: FxDashMap::default() }
  }

  /// Replace a module's recorded predicates. `transform` runs on every re-fetch, so upserting per
  /// module keeps the table honest. A global reset in `buildStart` would not: that hook also runs
  /// for the partial scans that re-transform only the changed modules, which would drop the
  /// predicates of every module the scan left alone.
  fn remember_globs(&self, id: &str, matchers: Vec<GlobMatcher>) {
    if matchers.is_empty() {
      self.glob_matchers.remove(id);
    } else {
      self.glob_matchers.insert(ArcStr::from(id), matchers);
    }
  }

  /// Drop a module's predicates — it no longer contains a glob (or no longer parses as JS).
  fn forget_globs(&self, id: &str) {
    // Most modules never contained a glob, and the table stays empty in projects that do not use
    // `import.meta.glob` at all, so skip normalizing the id in the common case.
    if !self.glob_matchers.is_empty() {
      self.glob_matchers.remove(&*id.to_slash_lossy());
    }
  }
}

impl Plugin for ViteImportGlobPlugin {
  fn name(&self) -> Cow<'static, str> {
    Cow::Borrowed("builtin:vite-import-glob")
  }

  fn register_hook_usage(&self) -> HookUsage {
    HookUsage::Transform | HookUsage::HotUpdate
  }

  async fn transform(
    &self,
    ctx: rolldown_plugin::SharedTransformPluginContext,
    args: &rolldown_plugin::HookTransformArgs<'_>,
  ) -> rolldown_plugin::HookTransformReturn {
    if !args.code.contains("import.meta.glob") {
      self.forget_globs(args.id);
      return Ok(None);
    }

    let allocator = oxc::allocator::Allocator::default();
    let Some(parser_ret) = parse_program(&allocator, args.code, args.module_type, args.id)? else {
      self.forget_globs(args.id);
      return Ok(None);
    };

    let id = args.id.to_slash_lossy();
    let root = self.root.as_ref().map(PathBuf::from);
    let root = root.as_ref().unwrap_or(ctx.cwd());
    let track_globs = ctx.options().is_dev_mode_enabled();
    let mut visitor = utils::GlobImportVisit {
      ctx: &ctx,
      root,
      id: &id,
      current: 0,
      code: args.code,
      magic_string: None,
      import_decls: Vec::new(),
      errors: Vec::new(),
      restore_query_extension: self.restore_query_extension,
      track_globs,
      matchers: Vec::new(),
    };
    visitor.visit_program(&parser_ret.program);
    if let Some(err) = visitor.errors.into_iter().next() {
      return Err(err);
    }
    if track_globs {
      self.remember_globs(&id, visitor.matchers);
    }
    if let Some(magic_string) = visitor.magic_string {
      return Ok(Some(HookTransformOutput {
        code: Some(magic_string.to_string()),
        map: HookTransformOutputMap::from_if_enabled(self.sourcemap, || {
          magic_string.source_map(string_wizard::SourceMapOptions {
            hires: string_wizard::Hires::Boundary,
            source: args.id.into(),
            ..Default::default()
          })
        }),
        ..Default::default()
      }));
    }
    Ok(None)
  }

  /// Mirrors vite's `vite:import-glob` `hotUpdate` hook: a file appearing or disappearing changes
  /// the result of every `import.meta.glob` that matches it, so those modules join the affected set
  /// and get re-transformed with the new file list.
  ///
  /// A content edit cannot change a glob's result *set*, so `update` is declined and the engine's
  /// default mapping stands — the same early return vite makes.
  async fn hot_update(
    &self,
    _ctx: &PluginContext,
    args: &HookHotUpdateArgs,
  ) -> HookHotUpdateReturn {
    if matches!(args.kind, WatcherChangeKind::Update) || self.glob_matchers.is_empty() {
      return Ok(None);
    }

    let mut selected = Vec::new();
    // Stat'd at most once for this file, and only once the exact predicates have missed: a directory
    // that just appeared inside a walked tree matches nothing, yet it has to claim its module anyway
    // — nothing watches a directory the walk never saw, so the files already inside it would stay
    // invisible. Gating on "is really a directory" is what keeps a stray file from doing the same.
    let mut is_dir = None;
    for entry in &self.glob_matchers {
      let id = entry.key();
      // The walk skips the glob's own module to avoid a self-import; the hook must not resurrect it.
      if id.as_str() == args.file.as_str() {
        continue;
      }
      let matchers = entry.value();
      let touched = matchers
        .iter()
        .any(|matcher| matcher.matches(&args.file) || matcher.touches_base(&args.file))
        || (*is_dir.get_or_insert_with(|| Path::new(args.file.as_str()).is_dir())
          && matchers.iter().any(|matcher| matcher.may_gain_matches_below(&args.file)));
      if touched {
        selected.push(id.clone());
      }
    }

    if selected.is_empty() {
      return Ok(None);
    }

    // Vite returns `[...oldModules, ...modules]`: the hook adds to the default set rather than
    // replacing it, so a file that is both a glob match and a module of its own still ships itself.
    let mut modules = args.modules.clone();
    for id in selected {
      if !modules.contains(&id) {
        modules.push(id);
      }
    }
    Ok(Some(modules))
  }
}
