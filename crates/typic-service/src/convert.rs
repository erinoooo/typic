//! Conversions from runtime types to wire types.
//!
//! This is the only place where the two representations meet, so either side can change
//! without touching the other.

use typic_core::{Event, Message, ModelStats, SessionMeta, TurnOutcome};
use typic_protocol::wire::{self, SessionEvent, SessionInfo};

/// Largest tool output carried in a live event. Typically the whole output: the runtime
/// already caps it, so this only guards against surprises.
pub const EVENT_PREVIEW_BYTES: usize = 64 * 1024;
/// Largest body of any single field in a history page. Storage keeps the full text.
pub const HISTORY_FIELD_BYTES: usize = 64 * 1024;
/// Total tool-call argument text carried for one assistant message. One message must stay well
/// inside the protocol's frame limit even when the model requested many tools.
const HISTORY_TOOL_ARGUMENT_BYTES: usize = 256 * 1024;
/// A message with more calls than this is a corrupt or runaway history entry; showing a
/// bounded prefix is better than making the whole page unreadable.
const HISTORY_MAX_TOOL_CALLS: usize = 256;

pub fn event(event: Event) -> SessionEvent {
    match event {
        Event::TextDelta(text) => SessionEvent::TextDelta { text },
        Event::ReasoningDelta(text) => SessionEvent::ReasoningDelta { text },
        Event::ToolCallStarted {
            call_id,
            tool,
            arguments,
        } => SessionEvent::ToolCallStarted {
            call_id,
            tool,
            arguments: preview(&arguments, EVENT_PREVIEW_BYTES),
        },
        Event::ToolCallFinished {
            call_id,
            tool,
            is_error,
            output,
        } => SessionEvent::ToolCallFinished {
            call_id,
            tool,
            is_error,
            output: preview(&output, EVENT_PREVIEW_BYTES),
        },
        Event::ModelCall(stats) => SessionEvent::ModelCall {
            ttft_ms: stats.ttft_ms,
            total_ms: stats.total_ms,
            input_tokens: stats.input_tokens,
            output_tokens: stats.output_tokens,
            estimated: stats.estimated,
        },
        Event::PlanUpdated(steps) => SessionEvent::PlanUpdated {
            steps: plan(&steps),
        },
    }
}

pub fn model_stats(stats: &ModelStats) -> wire::ModelStats {
    wire::ModelStats {
        ttft_ms: stats.ttft_ms,
        total_ms: stats.total_ms,
        input_tokens: stats.input_tokens,
        output_tokens: stats.output_tokens,
        estimated: stats.estimated,
    }
}

pub fn outcome(outcome: &TurnOutcome) -> SessionEvent {
    let message = match outcome {
        TurnOutcome::Failed(message) => Some(preview(message, EVENT_PREVIEW_BYTES)),
        _ => None,
    };
    SessionEvent::TurnFinished {
        outcome: outcome.as_str().to_owned(),
        message,
    }
}

pub fn message(message: &Message) -> wire::Message {
    match message {
        Message::System { content } => wire::Message::System {
            content: preview(content, HISTORY_FIELD_BYTES),
        },
        Message::User {
            content,
            attachments,
        } => wire::Message::User {
            content: preview(content, HISTORY_FIELD_BYTES),
            attachments: attachments
                .iter()
                .map(|attachment| wire::AttachmentInfo {
                    name: attachment.name.clone(),
                    mime: attachment.mime.clone(),
                })
                .collect(),
        },
        Message::Assistant {
            content,
            reasoning,
            tool_calls,
            stats,
        } => {
            let shown = tool_calls.len().min(HISTORY_MAX_TOOL_CALLS);
            let mut remaining = HISTORY_TOOL_ARGUMENT_BYTES;
            let mut converted = Vec::with_capacity(shown);
            for (index, call) in tool_calls.iter().take(shown).enumerate() {
                let calls_left = shown - index;
                let share = remaining / calls_left.max(1);
                let arguments = preview(&call.arguments, share);
                remaining = remaining.saturating_sub(arguments.len());
                converted.push(wire::ToolCall {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    arguments,
                });
            }
            wire::Message::Assistant {
                content: preview(content, HISTORY_FIELD_BYTES),
                reasoning: preview(reasoning, HISTORY_FIELD_BYTES),
                tool_calls: converted,
                stats: stats.as_ref().map(model_stats),
            }
        }
        Message::Tool {
            call_id,
            name,
            content,
            is_error,
        } => wire::Message::Tool {
            call_id: call_id.clone(),
            name: name.clone(),
            content: preview(content, HISTORY_FIELD_BYTES),
            is_error: *is_error,
        },
    }
}

pub fn session_info(
    meta: &SessionMeta,
    busy: bool,
    context_window: Option<u64>,
    input_price: Option<f64>,
    output_price: Option<f64>,
    budget_usd: Option<f64>,
) -> SessionInfo {
    SessionInfo {
        id: meta.id.clone(),
        title: meta.title.clone(),
        provider: meta.provider.clone(),
        model: meta.model.clone(),
        created_ms: meta.created_ms,
        workspace: meta.workspace.display().to_string(),
        context_window,
        input_price,
        output_price,
        cost_usd: meta.cost_micros as f64 / 1_000_000.0,
        budget_usd,
        mode: meta.mode.as_str().to_owned(),
        plan: plan(&meta.plan),
        parent_id: meta.parent_id.clone(),
        busy,
    }
}

/// Converts a core plan into its wire form.
pub fn plan(steps: &[typic_core::PlanStep]) -> Vec<wire::PlanStep> {
    steps
        .iter()
        .map(|step| wire::PlanStep {
            text: step.text.clone(),
            status: step.status.as_str().to_owned(),
        })
        .collect()
}

/// Truncates `text` to at most `max` bytes on a character boundary, marking the cut.
pub fn preview(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut cut = max;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}… [{} bytes omitted]", &text[..cut], text.len() - cut)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_keeps_short_text_and_cuts_long_text_safely() {
        assert_eq!(preview("abc", 10), "abc");
        let cut = preview("ééééé", 5);
        assert!(cut.starts_with("éé"));
        assert!(cut.contains("omitted"));
    }

    #[test]
    fn a_message_with_many_tool_calls_stays_small() {
        let calls = (0..1_000)
            .map(|index| typic_core::ToolCall {
                id: format!("call-{index}"),
                name: "write_file".into(),
                arguments: "x".repeat(1_000),
            })
            .collect();
        let original = Message::Assistant {
            content: "working".into(),
            reasoning: String::new(),
            tool_calls: calls,
            stats: None,
        };
        let converted = message(&original);
        let encoded = serde_json::to_vec(&converted).unwrap();
        assert!(
            encoded.len() < 600 * 1024,
            "a history message must stay well under the frame limit: {} bytes",
            encoded.len()
        );
        if let wire::Message::Assistant { tool_calls, .. } = converted {
            assert_eq!(tool_calls.len(), HISTORY_MAX_TOOL_CALLS);
            let arguments: usize = tool_calls.iter().map(|c| c.arguments.len()).sum();
            assert!(arguments <= HISTORY_TOOL_ARGUMENT_BYTES + HISTORY_MAX_TOOL_CALLS * 40);
        } else {
            panic!("expected an assistant message");
        }
    }

    #[test]
    fn model_calls_keep_their_numbers() {
        let event = event(Event::ModelCall(ModelStats {
            ttft_ms: Some(9),
            total_ms: 20,
            input_tokens: 3,
            output_tokens: 4,
            estimated: true,
        }));
        assert!(matches!(
            event,
            SessionEvent::ModelCall {
                ttft_ms: Some(9),
                total_ms: 20,
                input_tokens: 3,
                output_tokens: 4,
                estimated: true
            }
        ));
    }
}
