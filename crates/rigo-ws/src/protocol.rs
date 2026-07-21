//! Messages the web client sends. Server messages are built where they are sent.

use serde::Deserialize;
use serde_json::{Number, Value};

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum ClientMessage {
    // Early clients used the dotted names and `roomId`.
    #[serde(rename = "room:join", alias = "room.join")]
    RoomJoin {
        project_id: Option<String>,
        room_id: Option<String>,
    },
    #[serde(rename = "room:leave", alias = "room.leave")]
    RoomLeave,
    #[serde(rename = "heartbeat")]
    Heartbeat,
    #[serde(rename = "presence:update")]
    PresenceUpdate { data: PresenceUpdate },
    #[serde(rename = "chat:send")]
    ChatSend { data: ChatSend },
    #[serde(rename = "chat:typing")]
    ChatTyping { typing: bool },
    #[serde(rename = "awareness:file_open")]
    FileOpen { file_path: String },
    #[serde(rename = "awareness:file_close")]
    FileClose { file_path: String },
    #[serde(rename = "awareness:selection")]
    Selection { data: Value },
    #[serde(rename = "cursor:move")]
    CursorMove {
        file_path: String,
        line: Number,
        column: Number,
    },
    #[serde(rename = "yjs:sync-request")]
    YjsSync { file_path: Option<String> },
    #[serde(rename = "yjs:update")]
    YjsUpdate {
        data: String,
        file_path: Option<String>,
    },
    #[serde(rename = "ai:typing")]
    AiTyping { is_typing: bool },
    #[serde(rename = "visual-edit:select")]
    VisualSelect {
        selector: String,
        bounding_rect: Value,
    },
    #[serde(rename = "visual-edit:deselect")]
    VisualDeselect,
    #[serde(rename = "visual-edit:style-change")]
    VisualStyle {
        selector: String,
        property: String,
        value: String,
    },
    #[serde(rename = "visual-edit:text-change")]
    VisualText { selector: String, new_text: String },
    #[serde(rename = "visual-edit:cursor-move")]
    VisualCursor { x: Number, y: Number },
    #[serde(rename = "visual-edit:preview-refresh")]
    PreviewRefresh,
    #[serde(rename = "design-comment:add")]
    CommentAdd { data: CommentAdd },
    #[serde(rename = "design-comment:resolve")]
    CommentResolve { comment_id: String },
    #[serde(rename = "design-comment:unresolve")]
    CommentUnresolve { comment_id: String },
    #[serde(rename = "design-comment:delete")]
    CommentDelete { comment_id: String },
    /// Newer clients may send types this server does not know.
    #[serde(other)]
    Unknown,
}

impl ClientMessage {
    /// Whether this changes the project, or blocks others from changing it.
    pub fn needs_edit_access(&self) -> bool {
        matches!(
            self,
            Self::YjsUpdate { .. }
                | Self::VisualSelect { .. }
                | Self::VisualStyle { .. }
                | Self::VisualText { .. }
                | Self::PreviewRefresh
        )
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresenceUpdate {
    /// Absent leaves the file as it is; `null` clears it.
    #[serde(default, deserialize_with = "present")]
    pub current_file: Option<Option<String>>,
    pub current_view: Option<String>,
    pub status: Option<String>,
}

fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(d).map(Some)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSend {
    pub content: String,
    pub mentions: Option<Vec<String>>,
    pub parent_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentAdd {
    pub id: String,
    pub x_percent: Number,
    pub y_percent: Number,
    pub selector: Option<String>,
    pub page_path: String,
    pub content: String,
    pub parent_id: Option<String>,
}
