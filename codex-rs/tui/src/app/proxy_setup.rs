//! Persist the `/proxy` answers to the user's config.toml.

use super::*;
use crate::app_event::ProxyApiKey;
use crate::legacy_core::config::edit::ConfigEdit;

const PROVIDER_ID: &str = "ldex_proxy";

fn set(segments: &[&str], value: &str) -> ConfigEdit {
    ConfigEdit::SetPath {
        segments: segments.iter().map(ToString::to_string).collect(),
        value: toml_edit::value(value),
    }
}

impl App {
    pub(super) async fn save_proxy(
        &mut self,
        base_url: String,
        api_key: ProxyApiKey,
        model: String,
    ) {
        let provider = ["model_providers", PROVIDER_ID];
        let field = |name| [provider[0], provider[1], name];
        let result = ConfigEditsBuilder::new(&self.local_settings.codex_home)
            .with_edits([
                set(&field("name"), "Ldex proxy"),
                set(&field("base_url"), &base_url),
                set(&field("wire_api"), "responses"),
                set(&field("experimental_bearer_token"), &api_key.0),
                set(&["model_provider"], PROVIDER_ID),
                set(&["model"], &model),
            ])
            .apply()
            .await;
        match result {
            Ok(()) => self.chat_widget.add_info_message(
                format!("Proxy saved: {base_url} ({model})."),
                Some("Restart ldex to use it. `/proxy off` switches back.".to_string()),
            ),
            Err(err) => self
                .chat_widget
                .add_error_message(format!("Failed to save proxy: {err}")),
        }
    }

    pub(super) async fn disable_proxy(&mut self) {
        let result = ConfigEditsBuilder::new(&self.local_settings.codex_home)
            .with_edits([ConfigEdit::ClearPath {
                segments: vec!["model_provider".to_string()],
            }])
            .apply()
            .await;
        match result {
            Ok(()) => self.chat_widget.add_info_message(
                "Proxy turned off.".to_string(),
                Some("Restart ldex, then check the model with `/model`.".to_string()),
            ),
            Err(err) => self
                .chat_widget
                .add_error_message(format!("Failed to turn off proxy: {err}")),
        }
    }
}
