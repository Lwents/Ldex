//! `/proxy`: ask for an API base URL, key and model, one prompt at a time.

use super::*;
use crate::app_event::ProxyApiKey;

impl ChatWidget {
    pub(crate) fn open_proxy_url_prompt(&mut self) {
        let tx = self.app_event_tx.clone();
        let view = CustomPromptView::new(
            "Proxy URL (1/3)".to_string(),
            "https://example.com/v1".to_string(),
            /*initial_text*/ String::new(),
            /*context_label*/ None,
            Box::new(move |base_url: String| {
                tx.send(AppEvent::OpenProxyKeyPrompt { base_url });
            }),
        );
        self.bottom_pane.show_text_prompt(view);
    }

    pub(crate) fn open_proxy_key_prompt(&mut self, base_url: String) {
        if !base_url.starts_with("https://") && !base_url.starts_with("http://") {
            self.add_error_message("Proxy URL must start with http:// or https://".to_string());
            return;
        }
        let tx = self.app_event_tx.clone();
        let view = CustomPromptView::new(
            "API key (2/3)".to_string(),
            "Paste the key and press Enter".to_string(),
            /*initial_text*/ String::new(),
            /*context_label*/ None,
            Box::new(move |api_key: String| {
                tx.send(AppEvent::OpenProxyModelPrompt {
                    base_url: base_url.clone(),
                    api_key: ProxyApiKey(api_key),
                });
            }),
        )
        .masked();
        self.bottom_pane.show_text_prompt(view);
    }

    pub(crate) fn open_proxy_model_prompt(&mut self, base_url: String, api_key: ProxyApiKey) {
        let tx = self.app_event_tx.clone();
        let view = CustomPromptView::new(
            "Model (3/3)".to_string(),
            "Type the model name and press Enter".to_string(),
            /*initial_text*/ self.current_model().to_string(),
            /*context_label*/ None,
            Box::new(move |model: String| {
                tx.send(AppEvent::SaveProxy {
                    base_url: base_url.clone(),
                    api_key: api_key.clone(),
                    model,
                });
            }),
        );
        self.bottom_pane.show_text_prompt(view);
    }
}
