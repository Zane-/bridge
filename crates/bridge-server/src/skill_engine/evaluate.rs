//! Turn evaluation for [`SkillEngine`]: deterministic triggers, the skill-only cosine gate,
//! ranking, and prompt rendering for the hook and the Live Skill Trigger Tester.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bridge_core::{
    BridgeError, BridgeResult, DEFAULT_SKILLS_PROMPT_CHAR_BUDGET, MAX_TRIGGERED_SKILLS_PER_TURN,
    ProjectSkill, SkillActivationMode, SkillMode, SkillTriggerMatch, SkillTriggerTestRequest,
    SkillTriggerTestResponse, format_always_skills_prompt_section,
    format_triggered_skills_prompt_section,
};

use super::matcher::{
    PreparedTurn, dedupe_by_precedence, deterministic_hits, effective_skill_min_similarity,
    estimated_inject_chars, format_trigger_reason, rank_and_cap, score_triggered_skill,
    skill_eligible,
};
use super::{
    EMBEDDING_MODE_COSINE, EMBEDDING_MODE_DETERMINISTIC_ONLY, MAX_TRIGGER_TEST_PATHS,
    MAX_TRIGGER_TEST_QUERY_CHARS, MAX_TRIGGERED_SKILLS_CAP, SkillEngine, SkillTriggerEvaluation,
    SkillTurnInput, normalize_slug,
};
use crate::memory::EmbeddingProvider;

/// Query vector for one turn plus whether it came from the persistent query cache.
struct SemanticQuery {
    vector: Option<Vec<f32>>,
    cache_hit: bool,
}

/// Outcome of evaluating a single target skill against one eval case without applying the
/// live-turn `MAX_TRIGGERED_SKILLS_PER_TURN` truncation cap.
pub(crate) struct SingleSkillEvalOutcome {
    pub(crate) matched: Option<SkillTriggerMatch>,
    pub(crate) cosine_score: Option<f64>,
    pub(crate) used_cosine: bool,
    pub(crate) shadowed: bool,
}

fn always_match(skill: &ProjectSkill) -> SkillTriggerMatch {
    SkillTriggerMatch {
        skill_id: skill.id.clone(),
        name: skill.name.clone(),
        description: skill.description.clone(),
        source: skill.source,
        activation_mode: SkillActivationMode::Always,
        priority: skill.activation.priority,
        score: 0.0,
        cosine_score: None,
        matched_paths: Vec::new(),
        matched_keywords: Vec::new(),
        matched_errors: Vec::new(),
        reason: "always-on (mode match)".to_string(),
        estimated_chars: estimated_inject_chars(skill),
    }
}

fn render_triggered_section(pool: &[&ProjectSkill], triggered: &[SkillTriggerMatch]) -> String {
    let by_id: HashMap<&str, &ProjectSkill> = pool.iter().map(|s| (s.id.as_str(), *s)).collect();
    let pairs: Vec<(&ProjectSkill, &SkillTriggerMatch)> = triggered
        .iter()
        .filter_map(|m| by_id.get(m.skill_id.as_str()).map(|s| (*s, m)))
        .collect();
    format_triggered_skills_prompt_section(&pairs, DEFAULT_SKILLS_PROMPT_CHAR_BUDGET)
}

fn compose_prompt(
    skills: &[ProjectSkill],
    include_always: bool,
    mode: Option<SkillMode>,
    triggered_section: &str,
) -> String {
    let always_section = if include_always {
        format_always_skills_prompt_section(skills, mode, DEFAULT_SKILLS_PROMPT_CHAR_BUDGET)
    } else {
        String::new()
    };
    [always_section.trim(), triggered_section.trim()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

impl SkillEngine {
    /// Resolves the turn's query vector, keeping skill vectors fresh: synchronously for the
    /// tester (`sync_index`), in the background for live turns. Skips the embedding call
    /// entirely when no triggered skill has a vector (e.g. Ollama offline), so turns degrade to
    /// deterministic-only matching without added latency.
    async fn semantic_query(
        self: &Arc<Self>,
        slug: &str,
        skills: &[ProjectSkill],
        pool: &[&ProjectSkill],
        provider: &dyn EmbeddingProvider,
        query: &str,
        sync_index: bool,
    ) -> SemanticQuery {
        let none = SemanticQuery {
            vector: None,
            cache_hit: false,
        };
        if provider.is_lexical_only() || pool.is_empty() || query.trim().is_empty() {
            return none;
        }
        if sync_index {
            let summary = self.embed_project_skills(slug, skills, provider).await;
            self.record_embed_outcome(slug, &summary);
        } else {
            self.ensure_hydrated(slug).await;
            let indexable = Self::indexable_skills(skills);
            if self.count_stale(slug, &indexable, provider) > 0 {
                self.spawn_background_index(slug.to_string());
            }
        }
        let any_vector = pool.iter().any(|s| {
            self.vectors.has_current(
                slug,
                &s.id,
                provider.name(),
                provider.model(),
                &s.effective_intent_hash(),
            )
        });
        if !any_vector {
            return none;
        }
        match self.embed_query(slug, provider, query).await {
            Some((vector, cache_hit)) => SemanticQuery {
                vector: Some(vector),
                cache_hit,
            },
            None => none,
        }
    }

    /// Scores one triggered skill against `turn` and an optional `query_vector`, returning
    /// `(match, cosine_score)`.
    fn score_single_triggered_skill(
        &self,
        slug: &str,
        skill: &ProjectSkill,
        turn: &PreparedTurn,
        provider: &dyn EmbeddingProvider,
        query_vector: Option<&[f32]>,
    ) -> (Option<SkillTriggerMatch>, Option<f64>) {
        let model = provider.model();
        let hits = deterministic_hits(skill, turn);
        let cosine = query_vector.and_then(|q| {
            self.vectors.cosine(
                slug,
                &skill.id,
                provider.name(),
                model,
                &skill.effective_intent_hash(),
                q,
            )
        });
        let min_sim = effective_skill_min_similarity(skill.activation.min_similarity_bps, model);
        let matched =
            score_triggered_skill(&hits, cosine, min_sim, skill.activation.priority).map(|score| {
                SkillTriggerMatch {
                    skill_id: skill.id.clone(),
                    name: skill.name.clone(),
                    description: skill.description.clone(),
                    source: skill.source,
                    activation_mode: SkillActivationMode::Triggered,
                    priority: skill.activation.priority,
                    score,
                    cosine_score: cosine,
                    reason: format_trigger_reason(&hits, cosine, min_sim),
                    matched_paths: hits.paths,
                    matched_keywords: hits.keywords,
                    matched_errors: hits.errors,
                    estimated_chars: estimated_inject_chars(skill),
                }
            });
        (matched, cosine)
    }

    /// Scores every triggered skill in `pool`, returning the fired ones ranked and capped.
    fn score_pool(
        &self,
        slug: &str,
        pool: &[&ProjectSkill],
        turn: &PreparedTurn,
        provider: &dyn EmbeddingProvider,
        query_vector: Option<&[f32]>,
        cap: usize,
    ) -> Vec<SkillTriggerMatch> {
        let mut triggered = Vec::new();
        for skill in pool {
            if let (Some(hit), _) =
                self.score_single_triggered_skill(slug, skill, turn, provider, query_vector)
            {
                triggered.push(hit);
            }
        }
        rank_and_cap(&mut triggered, cap);
        triggered
    }

    /// Evaluates one target skill for `SkillEvalRunner` against a prepared turn without
    /// truncating against unrelated competing skills (`MAX_TRIGGERED_SKILLS_PER_TURN`).
    pub(crate) async fn evaluate_target_skill_for_eval(
        &self,
        slug: &str,
        active_deduped_ids: &HashSet<&str>,
        skill: &ProjectSkill,
        raw_query: &str,
        turn: &PreparedTurn,
        provider: &dyn EmbeddingProvider,
    ) -> SingleSkillEvalOutcome {
        if !active_deduped_ids.contains(skill.id.as_str()) {
            return SingleSkillEvalOutcome {
                matched: None,
                cosine_score: None,
                used_cosine: false,
                shadowed: true,
            };
        }
        if !skill_eligible(skill, turn.mode) {
            return SingleSkillEvalOutcome {
                matched: None,
                cosine_score: None,
                used_cosine: false,
                shadowed: false,
            };
        }
        match skill.activation.mode {
            SkillActivationMode::Manual => SingleSkillEvalOutcome {
                matched: None,
                cosine_score: None,
                used_cosine: false,
                shadowed: false,
            },
            SkillActivationMode::Always => SingleSkillEvalOutcome {
                matched: Some(always_match(skill)),
                cosine_score: None,
                used_cosine: false,
                shadowed: false,
            },
            SkillActivationMode::Triggered => {
                let query_vector = if !provider.is_lexical_only()
                    && !raw_query.trim().is_empty()
                    && self.vectors.has_current(
                        slug,
                        &skill.id,
                        provider.name(),
                        provider.model(),
                        &skill.effective_intent_hash(),
                    ) {
                    self.embed_query(slug, provider, raw_query)
                        .await
                        .map(|(v, _)| v)
                } else {
                    None
                };
                let used_cosine = query_vector.is_some();
                let (matched, cosine_score) = self.score_single_triggered_skill(
                    slug,
                    skill,
                    turn,
                    provider,
                    query_vector.as_deref(),
                );
                SingleSkillEvalOutcome {
                    matched,
                    cosine_score,
                    used_cosine,
                    shadowed: false,
                }
            }
        }
    }

    pub(crate) async fn evaluate_effective_with_vector(
        self: &Arc<Self>,
        slug: &str,
        effective_skills: &[ProjectSkill],
        provider: &dyn EmbeddingProvider,
        input: &SkillTurnInput,
        sync_index: bool,
    ) -> (SkillTriggerEvaluation, Option<Vec<f32>>) {
        let turn = PreparedTurn::new(&input.query, &input.touched_paths, input.mode);
        let eligible: Vec<&ProjectSkill> = dedupe_by_precedence(effective_skills)
            .into_iter()
            .filter(|s| skill_eligible(s, input.mode))
            .collect();
        let with_mode = |mode: SkillActivationMode| -> Vec<&ProjectSkill> {
            eligible
                .iter()
                .copied()
                .filter(|s| s.activation.mode == mode)
                .collect()
        };
        let triggered_pool = with_mode(SkillActivationMode::Triggered);
        let always_pool = if input.include_always {
            with_mode(SkillActivationMode::Always)
        } else {
            Vec::new()
        };

        let semantic = self
            .semantic_query(
                slug,
                effective_skills,
                &triggered_pool,
                provider,
                &input.query,
                sync_index,
            )
            .await;
        let cap = input
            .max_triggered
            .unwrap_or(MAX_TRIGGERED_SKILLS_PER_TURN)
            .clamp(1, MAX_TRIGGERED_SKILLS_CAP);
        let triggered = self.score_pool(
            slug,
            &triggered_pool,
            &turn,
            provider,
            semantic.vector.as_deref(),
            cap,
        );

        let triggered_prompt_section = render_triggered_section(&triggered_pool, &triggered);
        let prompt_section = compose_prompt(
            effective_skills,
            input.include_always,
            input.mode,
            &triggered_prompt_section,
        );
        let mut active_skills: Vec<SkillTriggerMatch> =
            always_pool.iter().map(|s| always_match(s)).collect();
        let always_count = active_skills.len();
        active_skills.extend(triggered.iter().cloned());
        let embedding_mode = if semantic.vector.is_some() {
            EMBEDDING_MODE_COSINE
        } else {
            EMBEDDING_MODE_DETERMINISTIC_ONLY
        };
        let eval = SkillTriggerEvaluation {
            response: SkillTriggerTestResponse {
                project_slug: slug.to_string(),
                evaluated_count: triggered_pool.len() + always_pool.len(),
                triggered_count: triggered.len(),
                always_count,
                active_skills,
                embedding_mode: embedding_mode.to_string(),
                prompt_section,
            },
            triggered,
            triggered_prompt_section,
            cache_hit: semantic.cache_hit,
        };
        (eval, semantic.vector)
    }

    /// Evaluates one turn against the project's effective skills.
    ///
    /// Only `triggered` skills auto-fire (deterministic triggers, or the skill-only cosine gate);
    /// `manual` skills never fire and `always` skills are listed only with `include_always`.
    /// With `sync_index`, missing skill vectors are embedded before matching (the trigger
    /// tester); otherwise they are embedded in the background so turns never wait on it.
    ///
    /// # Errors
    /// Returns [`BridgeError::NotFound`] for an unknown project, or any store error.
    pub async fn evaluate(
        self: &Arc<Self>,
        project_slug: &str,
        input: &SkillTurnInput,
        sync_index: bool,
    ) -> BridgeResult<SkillTriggerEvaluation> {
        let slug = normalize_slug(project_slug);
        let effective = self.load_effective_skills(&slug, false).await?;
        let provider = self.resolve_provider(&slug).await;
        let (eval, _vec) = self
            .evaluate_effective_with_vector(
                &slug,
                &effective.skills,
                provider.as_ref(),
                input,
                sync_index,
            )
            .await;
        Ok(eval)
    }

    /// Runs the Live Skill Trigger Tester (`POST /api/projects/{slug}/skills/test-triggers`).
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] for an oversized request, [`BridgeError::NotFound`]
    /// for an unknown project, or any store error.
    pub async fn test_triggers(
        self: &Arc<Self>,
        project_slug: &str,
        request: SkillTriggerTestRequest,
    ) -> BridgeResult<SkillTriggerTestResponse> {
        if request.query.chars().count() > MAX_TRIGGER_TEST_QUERY_CHARS {
            return Err(BridgeError::InvalidInput(format!(
                "query must be at most {MAX_TRIGGER_TEST_QUERY_CHARS} characters"
            )));
        }
        if request.touched_paths.len() > MAX_TRIGGER_TEST_PATHS {
            return Err(BridgeError::InvalidInput(format!(
                "touched_paths may have at most {MAX_TRIGGER_TEST_PATHS} entries"
            )));
        }
        let input = SkillTurnInput {
            query: request.query,
            mode: request.mode,
            touched_paths: request.touched_paths,
            max_triggered: request.max_triggered,
            include_always: request.include_always,
        };
        Ok(self.evaluate(project_slug, &input, true).await?.response)
    }
}
