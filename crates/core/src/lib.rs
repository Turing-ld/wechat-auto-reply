pub mod import;
pub mod models;
pub mod protocol;
pub mod template;

#[cfg(feature = "native")]
pub mod engine;
#[cfg(feature = "native")]
pub mod storage;

pub use import::{parse_import_json, parse_paste_list, ImportCandidate, ImportParseResult};
pub use models::*;
pub use protocol::*;
pub use template::{
    build_preview, render_message, template_uses_altname, validate_rendered_message,
    ALTNAME_PLACEHOLDER, MAX_MESSAGE_CHARS,
};

#[cfg(feature = "native")]
pub use engine::{
    AccountCheck, BatchController, BatchEngine, BridgeError, BridgeSendOutcome, NextSendStep,
    PreparedSend, SendRequest, WeChatBridge,
};
#[cfg(feature = "native")]
pub use storage::{atomic_write_json, FileLoadStatus, LocalStore};
