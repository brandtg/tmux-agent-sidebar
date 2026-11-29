mod button;
mod prompts;
mod section;

pub(in crate::ui) use button::has_info;
pub(crate) use prompts::prompt_for_agent;
pub(in crate::ui) use section::{materialize_copy_targets, section_lines, section_metrics};
// The animation gate in `state/layout.rs` must agree with the render
// window below, so the constant lives here and both sides import it.
pub(crate) use section::COPIED_FEEDBACK_DURATION;
