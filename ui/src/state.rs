use serde::{Deserialize, Serialize};
use wechat_tool_core::{AppSnapshotView, ConflictResolution};

#[derive(Serialize)]
pub struct EmptyArgs {}

#[derive(Serialize)]
pub struct TemplateArgs {
    pub template: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToggleRecipientArgs {
    pub row_id: String,
    pub selected: bool,
}

#[derive(Serialize)]
pub struct SelectAllArgs {
    pub selected: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RowIdArgs {
    pub row_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAltnameArgs {
    pub row_id: String,
    pub altname: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPasteArgs {
    pub raw_text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportJsonArgs {
    pub raw_json: String,
}

#[derive(Deserialize)]
pub struct ImportJsonResult {
    pub snapshot: AppSnapshotView,
    pub ignored_state_fields_count: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveConflictArgs {
    pub conflict_id: String,
    pub resolution: ConflictResolution,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BindUnmatchedArgs {
    pub original_id: String,
    pub altname: String,
    pub target_row_id: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartBatchArgs {
    pub resume_confirmed: bool,
}
