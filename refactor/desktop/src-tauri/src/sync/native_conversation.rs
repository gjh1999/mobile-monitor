use crate::conversation::{AdapterOutcome, ConversationAdapter, ConversationEvent, NativeDelete};
use crate::json::Value;

/// Adapts a request connection to the process that owns the native Codex session.
pub struct NativeConversationAdapter<F> {
    request: F,
}

impl<F> NativeConversationAdapter<F>
where
    F: FnMut(Value) -> Option<Value>,
{
    pub fn new(request: F) -> Self {
        Self { request }
    }

    fn call(&mut self, operation: &str, thread_id: &str, fields: Vec<(&str, Value)>) -> Value {
        let mut payload = vec![
            ("operation", Value::str(operation)),
            ("thread_id", Value::str(thread_id)),
        ];
        payload.extend(fields);
        (self.request)(Value::object(payload)).unwrap_or(Value::Null)
    }
}

fn delivery_outcome(response: Value) -> AdapterOutcome {
    match response.get("state").and_then(Value::as_str) {
        Some("confirmed") => AdapterOutcome::Delivered {
            receipt: response.string_field("turn_id").filter(|id| !id.is_empty()),
        },
        Some("pending") => AdapterOutcome::NotDelivered {
            reason: "native_not_sent".to_string(),
        },
        _ => AdapterOutcome::Unknown {
            reason: "native_receipt_unavailable".to_string(),
        },
    }
}

impl<F> ConversationAdapter for NativeConversationAdapter<F>
where
    F: FnMut(Value) -> Option<Value>,
{
    fn deliver(&mut self, event: &ConversationEvent) -> AdapterOutcome {
        delivery_outcome(self.call(
            "deliver", &event.thread_id,
            vec![
                ("item_id", Value::str(event.item_id.as_str())),
                ("content", Value::str(event.content.as_str())),
            ],
        ))
    }

    fn probe(&mut self, event: &ConversationEvent) -> AdapterOutcome {
        delivery_outcome(self.call(
            "probe", &event.thread_id,
            vec![("item_id", Value::str(event.item_id.as_str()))],
        ))
    }

    fn prepare_delete(&mut self, thread_id: &str, _summary: &str) -> NativeDelete {
        let response = self.call("prepare_delete", thread_id, Vec::new());
        match response.get("state").and_then(Value::as_str) {
            Some("ready") => NativeDelete::Ready,
            _ => NativeDelete::Unknown {
                reason: "native_retirement_unconfirmed".to_string(),
            },
        }
    }

    fn clear_native(&mut self, thread_id: &str) -> AdapterOutcome {
        delivery_outcome(self.call("clear_native", thread_id, Vec::new()))
    }
}
