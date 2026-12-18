use std::sync::Arc;

use axum::http::HeaderMap;
use kernel::AppState;

use crate::editor::Editor;

#[derive(Clone)]
pub(crate) struct Konae {
    pub kernel: AppState,
    pub passkeys: crate::owners::passkeys::Challenges,
    pub reviews: crate::projects::build_review::Reviews,
    pub setup_key: String,
    pub editor: Option<Arc<Editor>>,
}

impl Konae {
    pub(crate) fn serves_editor_on(&self, headers: &HeaderMap) -> bool {
        self.editor
            .as_ref()
            .is_some_and(|editor| editor.answers_host(headers))
    }
}

impl std::ops::Deref for Konae {
    type Target = AppState;

    fn deref(&self) -> &AppState {
        &self.kernel
    }
}

#[cfg(test)]
impl Konae {
    pub(crate) fn for_test(mut kernel: AppState) -> Self {
        std::fs::create_dir_all(&kernel.data_root).expect("create the test Konae directory");
        kernel.installation = std::sync::Arc::new(crate::mcp::installation());
        crate::mcp::initialize_store(&kernel.data_root).expect("initialize the test Konae catalogue");
        Self {
            kernel,
            passkeys: Default::default(),
            reviews: Default::default(),
            setup_key: "test-admin".into(),
            editor: None,
        }
    }
}
