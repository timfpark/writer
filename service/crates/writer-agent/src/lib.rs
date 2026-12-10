//! Pair-writer agent coordinator, 19,000-word reading assembly, bounded
//! revived-thread diff, prompt registry, quietness gates, review parsing and
//! anchoring, living-artifact merging, and A/B trial orchestration
//! (ADR 0013 and ADR 0014).
//!
//! No type here comes from axum, Tower, or utoipa, and nothing logs request,
//! document, or reply text.

pub mod ab;
pub mod artifacts;
pub mod coordinator;
pub mod diff;
pub mod prompt;
pub mod quietness;
pub mod reading;
pub mod review;

pub use ab::{
    build_trial_cost_estimate, build_trial_view, end_ab_trial_if_baseline_changed,
    evaluate_trial_sampling, random_bool, random_uuid_v4, validate_and_build_ab_trial,
};
pub use artifacts::{
    compute_entry_id, continuity_dedup_key, continuity_finding_id, continuity_schema,
    deduplicate_continuity_candidates, facts_indicate_conflict, format_story_notes_for_prompt,
    format_timeline_for_prompt, living_artifacts_for_chat, merge_book_artifacts,
    parse_continuity_response, parse_story_notes_response, parse_timeline_response,
    story_notes_schema, timeline_schema,
};
pub use coordinator::{AgentCoordinator, DEFAULT_CHAPTER_SETTLE_DELAY};
pub use diff::{MAX_REVIVAL_DIFF_WORDS, compute_revival_diff};
pub use prompt::{
    CatalogPrompt, PromptRegistry, PromptTemplate, conversation_concise_prompt,
    conversation_grounded_prompt, conversation_sharp_prompt,
};
pub use quietness::{
    CHAPTER_MIN_WORDS, CapCandidate, DocumentShape, MAX_FINDINGS_PER_CHAPTER,
    MAX_PAUSE_FINDINGS_PER_SCENE, SCENE_MIN_WORDS, apply_density_caps, apply_scene_density_caps,
    detect_document_shape, is_fiction_only_agent, pause_quietness_skip_reason,
};
pub use reading::{
    READING_LIMIT_WORDS, RESERVE_WORDS, assemble_reading, count_words, strip_markdown_inline,
};
pub use writer_agent_contract::*;
