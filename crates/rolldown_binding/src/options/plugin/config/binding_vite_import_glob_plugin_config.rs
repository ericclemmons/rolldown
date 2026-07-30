use rolldown_plugin_vite_import_glob::ViteImportGlobPlugin;

#[napi_derive::napi(object)]
#[derive(Debug, Default)]
pub struct BindingViteImportGlobPluginConfig {
  pub root: Option<String>,
  pub sourcemap: Option<bool>,
  pub restore_query_extension: Option<bool>,
}

impl From<BindingViteImportGlobPluginConfig> for ViteImportGlobPlugin {
  fn from(value: BindingViteImportGlobPluginConfig) -> Self {
    Self::new(
      value.root,
      value.sourcemap.unwrap_or_default(),
      value.restore_query_extension.unwrap_or_default(),
    )
  }
}
