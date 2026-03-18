use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub v: u32,
    pub kind: String,
    pub id: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResponseEnvelope {
    pub v: u32,
    pub kind: String,
    pub id: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorBody>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub v: u32,
    pub kind: String,
    pub event: String,
    pub window_id: String,
    pub data: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelloParams {
    pub client_name: String,
    pub client_version: String,
    pub protocol_min: u32,
    pub protocol_max: u32,
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    Html { html: String },
    Url { url: String },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CursorOffset {
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WindowOptions {
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    #[serde(default)]
    pub frameless: Option<bool>,
    #[serde(default)]
    pub floating: Option<bool>,
    #[serde(default)]
    pub transparent: Option<bool>,
    #[serde(default)]
    pub click_through: Option<bool>,
    #[serde(default)]
    pub follow_cursor: Option<bool>,
    #[serde(default)]
    pub follow_mode: Option<String>,
    #[serde(default)]
    pub cursor_anchor: Option<String>,
    #[serde(default)]
    pub cursor_offset: Option<CursorOffset>,
    #[serde(default)]
    pub hidden: Option<bool>,
    #[serde(default)]
    pub auto_close: Option<bool>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenParams {
    pub source: Source,
    #[serde(default)]
    pub options: WindowOptions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptParams {
    pub source: Source,
    #[serde(default)]
    pub options: WindowOptions,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShowPatch {
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FollowCursorPatch {
    pub enabled: bool,
    #[serde(default)]
    pub anchor: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdatePatch {
    #[serde(default)]
    pub html: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub js: Option<String>,
    #[serde(default)]
    pub show: Option<ShowPatch>,
    #[serde(default)]
    pub follow_cursor: Option<FollowCursorPatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateParams {
    pub window_id: String,
    pub patch: UpdatePatch,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloseParams {
    pub window_id: String,
}

impl ResponseEnvelope {
    pub fn ok(id: impl Into<String>, result: Value) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            kind: "response".to_owned(),
            id: id.into(),
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: impl Into<String>, code: &str, message: impl Into<String>) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            kind: "response".to_owned(),
            id: id.into(),
            ok: false,
            result: None,
            error: Some(ErrorBody {
                code: code.to_owned(),
                message: message.into(),
                details: None,
            }),
        }
    }
}

impl EventEnvelope {
    pub fn new(event: &str, window_id: impl Into<String>, data: Value) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            kind: "event".to_owned(),
            event: event.to_owned(),
            window_id: window_id.into(),
            data,
        }
    }
}
