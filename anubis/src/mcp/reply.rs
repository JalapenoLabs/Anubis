//! Everything a tool may answer: a result, a request for input, or a task.
//!
//! A tool's closure answers anything that converts into a [`Reply`], so each
//! outcome is written as itself and the common one costs nothing:
//!
//! - a JSON value or an [`Answer`]: the result, now;
//! - [`InputRequests`]: the person must answer something first, and the
//!   client will call again with their answers;
//! - a [`StartedTask`]: the work outlasts the request, and the client polls.
//!
//! ```ignore
//! Tool::new("rerun", "Re-run an entry.", |call: ToolCall| async move {
//!     match call.elicited("confirm") {
//!         Some(Elicited::Accepted(_)) => Ok(Reply::from(rerun(&call).await?)),
//!         Some(_) => Ok(json!({ "rerun": false }).into()),
//!         None => Ok(InputRequests::new().elicit("confirm", confirm_form()).into()),
//!     }
//! })
//! ```

use serde_json::Value;

use crate::mcp::Answer;
use crate::mcp::elicit::InputRequests;
use crate::mcp::tasks::StartedTask;

/// What a tool answers when it ran without failing.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Reply {
    /// The result.
    Answer(Answer),
    /// Input the person must give before the tool can finish.
    InputRequired(InputRequests),
    /// A task the client polls for the result.
    Task(StartedTask),
}

impl From<Answer> for Reply {
    fn from(answer: Answer) -> Self {
        Self::Answer(answer)
    }
}

impl From<Value> for Reply {
    /// A JSON value is the structured content of an [`Answer`].
    fn from(value: Value) -> Self {
        Self::Answer(Answer::from(value))
    }
}

impl From<InputRequests> for Reply {
    fn from(requests: InputRequests) -> Self {
        Self::InputRequired(requests)
    }
}

impl From<StartedTask> for Reply {
    fn from(task: StartedTask) -> Self {
        Self::Task(task)
    }
}
