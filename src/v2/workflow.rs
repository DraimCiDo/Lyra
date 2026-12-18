use crate::{agent_runtime, skills::SkillPack};
use clap::ValueEnum;
use serde_json::{Value, json};
use std::io;

const CATALOG: &str = include_str!("workflow-skills.json");

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum Workflow {
    /// Keep a coding change small, with explicit scope and acceptance criteria.
    FocusedChange,
    /// Prepare a verifiable proposal and distinguish evidence from review.
    CheckedChange,
}

impl Workflow {
    fn id(self) -> &'static str {
        match self {
            Self::FocusedChange => "focused-change",
            Self::CheckedChange => "checked-change",
        }
    }

    pub(super) fn guidance(self) -> io::Result<String> {
        let pack: SkillPack = serde_json::from_str(CATALOG).map_err(io::Error::other)?;
        agent_runtime::skill_instructions(Some(&pack), &[self.id().to_owned()])
    }

    #[cfg(feature = "desktop")]
    pub(super) fn description(self) -> Option<&'static str> {
        use std::sync::OnceLock;
        static PACK: OnceLock<Option<SkillPack>> = OnceLock::new();
        PACK.get_or_init(|| serde_json::from_str(CATALOG).ok())
            .as_ref()?
            .skills
            .iter()
            .find(|skill| skill.id == self.id())
            .map(|skill| skill.description.as_str())
    }
}

pub(super) fn add_guidance(prompt: &mut Value, guidance: Option<&str>) -> bool {
    if let Some(guidance) = guidance
        && prompt.get("remaining_calls").is_some()
    {
        prompt["workflow_guidance"] = json!(guidance);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_is_bounded_and_contains_only_the_two_explicit_workflows() {
        let pack: SkillPack = serde_json::from_str(CATALOG).unwrap();
        assert_eq!(pack.skills.len(), 2);
        for (preset, expected, other) in [
            (Workflow::FocusedChange, "focused-change", "checked-change"),
            (Workflow::CheckedChange, "checked-change", "focused-change"),
        ] {
            let text = preset.guidance().unwrap();
            assert!(text.contains(&format!("Skill: {expected}")));
            assert!(!text.contains(&format!("Skill: {other}")));
            assert!(text.len() <= 1024);
        }
    }

    #[test]
    fn opt_in_adds_guidance_only_to_coder_prompt_without_rewriting_task_or_policy() {
        let baseline = json!({
            "task": "Literal --workflow checked-change remains task text",
            "instructions": "Existing action policy",
            "remaining_calls": 4,
            "observations": [],
        });
        let mut prompt = baseline.clone();
        assert!(!add_guidance(&mut prompt, None));
        assert_eq!(prompt, baseline);
        let guidance = Workflow::CheckedChange.guidance().unwrap();
        assert!(add_guidance(&mut prompt, Some(&guidance)));
        assert_eq!(
            prompt.as_object_mut().unwrap().remove("workflow_guidance"),
            Some(json!(guidance))
        );
        assert_eq!(prompt, baseline);
        let mut review =
            json!({"task": baseline["task"], "instructions": "Review only", "edits": []});
        let untouched = review.clone();
        assert!(!add_guidance(&mut review, Some(&guidance)));
        assert_eq!(review, untouched);
    }
}
