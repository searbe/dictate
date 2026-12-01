//! The built-in prompts for the language model, one text file each in core/prompts/ (built into the program),
//! kept apart from the code that uses them.
//!
//! Cleanup, the default refinements and the live summary's prompt are only where the user's own copies start
//! from: theirs are kept in the data folder and edited on the Refinements page.

/// The text of prompts/<name>.txt, exactly as it is in the file; "" if there's no such prompt.
pub fn load(name: &str) -> &'static str {
    match name {
        "cleanup" => include_str!("../prompts/cleanup.txt"),
        "guard" => include_str!("../prompts/guard.txt"),
        "refinement-ai-agent" => include_str!("../prompts/refinement-ai-agent.txt"),
        "refinement-email" => include_str!("../prompts/refinement-email.txt"),
        "refinement-slack" => include_str!("../prompts/refinement-slack.txt"),
        "refinement-whatsapp" => include_str!("../prompts/refinement-whatsapp.txt"),
        "summary" => include_str!("../prompts/summary.txt"),
        "topics" => include_str!("../prompts/topics.txt"),
        "topics-merge" => include_str!("../prompts/topics-merge.txt"),
        "topics-same" => include_str!("../prompts/topics-same.txt"),
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_prompt_is_there() {
        for name in ["cleanup", "guard", "refinement-ai-agent", "refinement-email", "refinement-slack", "refinement-whatsapp", "summary", "topics", "topics-merge", "topics-same"] {
            assert!(!load(name).is_empty(), "{name}");
        }
        assert_eq!(load("no-such-prompt"), "");
    }
}
