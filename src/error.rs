use serde::Serialize;
use serde_json::{Value, json};

pub type Result<T = Value> = std::result::Result<T, Box<Error>>;

#[derive(Debug, Serialize)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    pub applied: Value,
    pub state: Value,
    pub details: Value,
    pub recovery: Value,
}

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Box<Self> {
        Box::new(Self {
            code,
            message: message.into(),
            applied: json!(false),
            state: Value::Null,
            details: Value::Null,
            recovery: Value::Null,
        })
    }

    pub fn details(mut self: Box<Self>, details: Value) -> Box<Self> {
        self.details = details;
        self
    }

    pub fn state(mut self: Box<Self>, state: Value) -> Box<Self> {
        self.state = state;
        self
    }

    pub fn recovery(mut self: Box<Self>, recovery: &str) -> Box<Self> {
        self.recovery = json!(recovery);
        self
    }

    pub fn applied(mut self: Box<Self>) -> Box<Self> {
        self.applied = json!(true);
        self
    }

    pub fn unknown(mut self: Box<Self>) -> Box<Self> {
        self.applied = json!("unknown");
        self.recovery("task status")
    }
}

impl From<std::io::Error> for Box<Error> {
    fn from(value: std::io::Error) -> Self {
        Error::new("IO_FAILURE", value.to_string())
    }
}
