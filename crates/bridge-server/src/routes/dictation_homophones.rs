//! Contextual homophone disambiguation rules for local dictation normalization.
//!
//! Rewrites engineering homophones (`Maine`/`main`, `cash`/`cache`, `sequel`/`SQL`, `sink`/`sync`,
//! `deck`/`DAG`) only when surrounding cues support the technical sense and everyday/geographic
//! guard words are absent.

use super::dictation_context::PolishContext;
use super::dictation_local::{TokenSpan, apply_replacements, has_word, match_case, tokenize};

const MAINE_RIGHT_CUES: &str = "app baseline branch branches build builds checkout ci commit \
    commits crate entry file function head loop merge module package pipeline pr process ref \
    repo server test tests thread trunk worktree";

const MAINE_GIT_VERBS: &str = "ahead backport based behind branch branched checkout cherry-pick \
    commit committed committing compare cut default deploy diff diverge diverged fetch fetched \
    fork forked land landed landing merge merged merging point pointing port pull pulled pulling \
    push pushed pushing rebase rebased rebasing reset ship split switch switched sync synced \
    target targeting";

const MAINE_GEO_GUARDS: &str = "augusta avenue bangor born coast coastal coon driving england \
    flying harbor holiday live living lobster moved northern portland road shore southern state \
    street travel traveling trip vacation visit visiting weather";

const GIT_SENTENCE_CUES: &str = "branch branches checkout cherry-pick ci commit commits conflict \
    conflicts diff git merge merged origin pr pull push rebase repo sha upstream worktree";

const CACHE_RIGHT_CUES: &str = "artifact artifacts backend build bust buster busting clear \
    coherence control dir directory embedding embeddings entries entry evict eviction file flush \
    header headers hit hits index invalidate invalidation key keys layer lifecycle limit line \
    lines lookup memory miss misses path policy prune purge query rebuild refresh registry \
    response size stampede stats storage store table ttl vector warm warming";

const CACHE_LEFT_CUES: &str = "browser build bust bypass cargo cdn clear client cold cpu disk dns \
    docker embedding evict flush hot http in-memory invalidate invalidating l1 l2 l3 layer lfu \
    local lru memory npm page persistent pip prune purge query redis remote server shared stale \
    symbol ttl vector warm warming";

const CASH_FINANCIAL_GUARDS: &str = "atm back balance bank deposit dollar dollars flow hard money \
    only paid pay paying payment payments petty prize refund register tip tips withdraw";

pub(crate) const SQL_CUES: &str = "ansi backup clause client cluster column columns connection \
    constraint constraints database databases db delete dialect driver dump engine fts fts5 \
    index indexes indices injection insert instance join joins migration migrations mysql orm \
    parameterized postgres postgresql prepared queries query replica row rows schema schemas \
    select server sqlite statement statements store syntax table tables transaction transactions \
    trigger triggers wal where";

pub(crate) const SEQUEL_MEDIA_GUARDS: &str = "actor book cinema director episode film franchise \
    game movie novel prequel season series theater theatre trailer trilogy watch watching";

const SYNC_LEFT_CUES: &str = "auto background bidirectional branch branches calendar clock cloud \
    config discord force frame full git github incremental live manual one-way periodic realtime \
    real-time repo reset state task tasks time token trigger two-way";

const SYNC_RIGHT_CUES: &str = "across between branch branches changes comments commits config \
    conflict conflicts cursor discord drift error errors failed failing file files github \
    interval issues items job jobs lag loop now pr prs repo repos reviews runner settings state \
    status task tasks timeout token up updates with worker";

const SINK_PHYSICAL_GUARDS: &str = "bathroom boat data dishes drain event faucet heat kitchen log \
    metric plumbing ship swim wash washing water";

const DAG_CUES: &str = "acyclic blocked blocker blockers blocking build child commit commits \
    cycle cycles cyclic dependencies dependency directed edge edges execution git graph leaf \
    leaves merge node nodes parent pipeline plan planner root roots scheduler scheduling task \
    tasks topo topological traversal traverse workflow workflows";

const DECK_EVERYDAY_GUARDS: &str = "backyard boat card cards cassette double flight hands lower \
    magic patio pitch poker presentation ship skateboard slide slides steam stream tape tarot \
    triple upper wood wooden";

/// Applies contextual homophone rewrites while preserving whitespace and punctuation.
#[must_use]
pub(crate) fn normalize_contextual_homophones(text: &str, ctx: &PolishContext) -> String {
    let tokens = tokenize(text);
    let mut edits: Vec<(usize, usize, String)> = Vec::new();

    for (i, tok) in tokens.iter().enumerate() {
        if tok.quoted_code || tok.core.starts_with('@') || tok.core.contains("://") {
            continue;
        }
        if let Some((prefix, tail)) = tok.core.rsplit_once('/')
            && tail.eq_ignore_ascii_case("maine")
            && matches!(
                prefix.to_ascii_lowercase().as_str(),
                "origin" | "upstream" | "heads" | "refs/heads" | "remotes/origin"
            )
        {
            edits.push((
                tok.start,
                tok.end,
                format!("{}{prefix}/main{}", tok.lead, tok.trail),
            ));
            continue;
        }
        let rep = match tok.lower.as_str() {
            "maine" if should_rewrite_maine(&tokens, i, ctx) => {
                Some(match_case(tok.core, "main", tok.sentence_start))
            }
            "cash" | "cashed" | "cashing" | "cashes" if should_rewrite_cash(&tokens, i) => {
                let target = match tok.lower.as_str() {
                    "cashed" => "cached",
                    "cashing" => "caching",
                    "cashes" => "caches",
                    _ => "cache",
                };
                Some(match_case(tok.core, target, tok.sentence_start))
            }
            "sequel" if should_rewrite_sequel(&tokens, i, ctx) => Some("SQL".to_string()),
            "sink" | "sinking" | "sinks" | "sinked" if should_rewrite_sink(&tokens, i) => {
                let target = match tok.lower.as_str() {
                    "sinking" => "syncing",
                    "sinks" => "syncs",
                    "sinked" => "synced",
                    _ => "sync",
                };
                Some(match_case(tok.core, target, tok.sentence_start))
            }
            "deck" if should_rewrite_deck(&tokens, i, ctx) => Some("DAG".to_string()),
            _ => None,
        };
        if let Some(rep) = rep {
            edits.push((
                tok.start,
                tok.end,
                format!("{}{rep}{}", tok.lead, tok.trail),
            ));
        }
    }
    apply_replacements(text, &edits)
}

fn neighbor_word<'a>(tokens: &'a [TokenSpan<'a>], idx: usize, delta: isize) -> Option<&'a str> {
    tokens
        .get(idx.checked_add_signed(delta)?)
        .map(|t| t.lower.as_str())
}

fn window_has(tokens: &[TokenSpan<'_>], idx: usize, radius: usize, list: &str) -> bool {
    let start = idx.saturating_sub(radius);
    let end = (idx + radius + 1).min(tokens.len());
    tokens[start..end]
        .iter()
        .enumerate()
        .any(|(offset, t)| start + offset != idx && has_word(list, &t.lower))
}

fn should_rewrite_maine(tokens: &[TokenSpan<'_>], idx: usize, ctx: &PolishContext) -> bool {
    let (left2, left1) = (
        neighbor_word(tokens, idx, -2),
        neighbor_word(tokens, idx, -1),
    );
    let (right1, right2) = (neighbor_word(tokens, idx, 1), neighbor_word(tokens, idx, 2));

    if right1.is_some_and(|w| has_word(MAINE_RIGHT_CUES, w)) {
        return true;
    }
    if tokens[idx].after_comma || window_has(tokens, idx, 3, MAINE_GEO_GUARDS) {
        return false;
    }
    if matches!(left1, Some("on" | "into" | "onto" | "against" | "off"))
        || left1.is_some_and(|w| has_word(MAINE_GIT_VERBS, w))
        || (matches!(left1, Some("to" | "from"))
            && left2.is_some_and(|w| has_word(MAINE_GIT_VERBS, w)))
        || right2.is_some_and(|w| matches!(w, "branch" | "repo" | "worktree" | "build"))
    {
        return true;
    }
    let sentence_is_git = tokens
        .iter()
        .enumerate()
        .any(|(j, t)| j != idx && has_word(GIT_SENTENCE_CUES, &t.lower));
    let main_in_ctx = ctx
        .candidates
        .iter()
        .any(|c| c.trim().eq_ignore_ascii_case("main"));
    sentence_is_git && main_in_ctx && left1 != Some("in")
}

fn should_rewrite_cash(tokens: &[TokenSpan<'_>], idx: usize) -> bool {
    if window_has(tokens, idx, 3, CASH_FINANCIAL_GUARDS) {
        return false;
    }
    let (left2, left1) = (
        neighbor_word(tokens, idx, -2),
        neighbor_word(tokens, idx, -1),
    );
    let right1 = neighbor_word(tokens, idx, 1);
    right1.is_some_and(|w| has_word(CACHE_RIGHT_CUES, w))
        || left1.is_some_and(|w| has_word(CACHE_LEFT_CUES, w))
        || (matches!(left1, Some("the" | "a" | "our" | "this" | "from" | "in"))
            && left2.is_some_and(|w| has_word(CACHE_LEFT_CUES, w)))
        || window_has(tokens, idx, 4, CACHE_RIGHT_CUES)
}

/// Checks whether the active sentence tail of `draft_prefix` (last 8 words after sentence end)
/// contains any word from `cues`.
#[must_use]
pub(crate) fn draft_prefix_tail_has(ctx: &PolishContext, cues: &str) -> bool {
    let Some(prefix) = ctx.draft_prefix.as_deref() else {
        return false;
    };
    let active_clause = prefix
        .rsplit(['.', '!', '?', '\n'])
        .next()
        .unwrap_or(prefix);
    active_clause.split_whitespace().rev().take(8).any(|raw| {
        let word = raw
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
            .to_ascii_lowercase();
        !word.is_empty() && has_word(cues, &word)
    })
}

fn should_rewrite_sequel(tokens: &[TokenSpan<'_>], idx: usize, ctx: &PolishContext) -> bool {
    if window_has(tokens, idx, 4, SEQUEL_MEDIA_GUARDS) {
        return false;
    }
    let (left1, right1) = (
        neighbor_word(tokens, idx, -1),
        neighbor_word(tokens, idx, 1),
    );
    right1.is_some_and(|w| has_word(SQL_CUES, w))
        || left1.is_some_and(|w| has_word(SQL_CUES, w))
        || matches!(
            left1,
            Some("raw" | "inline" | "plain" | "pure" | "dynamic" | "slow" | "invalid" | "custom")
        )
        || tokens
            .iter()
            .enumerate()
            .any(|(j, t)| j != idx && has_word(SQL_CUES, &t.lower))
        || draft_prefix_tail_has(ctx, SQL_CUES)
}

fn should_rewrite_sink(tokens: &[TokenSpan<'_>], idx: usize) -> bool {
    if window_has(tokens, idx, 2, SINK_PHYSICAL_GUARDS) {
        return false;
    }
    let (left2, left1) = (
        neighbor_word(tokens, idx, -2),
        neighbor_word(tokens, idx, -1),
    );
    let (right1, right2) = (neighbor_word(tokens, idx, 1), neighbor_word(tokens, idx, 2));
    left1 == Some("in")
        || (left2 == Some("out") && left1 == Some("of"))
        || left1.is_some_and(|w| has_word(SYNC_LEFT_CUES, w))
        || right1.is_some_and(|w| has_word(SYNC_RIGHT_CUES, w))
        || (matches!(right1, Some("the" | "our" | "all" | "my"))
            && right2.is_some_and(|w| has_word(SYNC_RIGHT_CUES, w)))
}

fn should_rewrite_deck(tokens: &[TokenSpan<'_>], idx: usize, ctx: &PolishContext) -> bool {
    if window_has(tokens, idx, 3, DECK_EVERYDAY_GUARDS)
        || neighbor_word(tokens, idx, -1) == Some("on")
    {
        return false;
    }
    window_has(tokens, idx, 4, DAG_CUES)
        || (ctx
            .candidates
            .iter()
            .any(|c| c.trim().eq_ignore_ascii_case("dag"))
            && tokens
                .iter()
                .enumerate()
                .any(|(j, t)| j != idx && has_word(DAG_CUES, &t.lower)))
}

#[cfg(test)]
mod tests {
    use super::super::dictation::PolishMessageContext;
    use super::super::dictation_local::polish_locally;
    use super::*;

    #[test]
    fn default_candidates_do_not_corrupt_plain_sequel_phrases() {
        let default_ctx = PolishContext {
            candidates: vec!["SQL".into(), "SQLite".into(), "main".into(), "DAG".into()],
            ..Default::default()
        };
        assert_eq!(
            polish_locally("did you like the sequel?", &default_ctx),
            "did you like the sequel?"
        );
        assert_eq!(
            polish_locally("there is no sequel", &default_ctx),
            "there is no sequel"
        );
        assert_eq!(
            polish_locally("my sequel comes out next week", &default_ctx),
            "my sequel comes out next week"
        );
        assert_eq!(
            polish_locally("check the sequel query", &default_ctx),
            "check the SQL query"
        );
        assert_eq!(
            polish_locally("we use a no sequel database", &default_ctx),
            "we use a NoSQL database"
        );
        assert_eq!(
            polish_locally("connect to the my sequel server", &default_ctx),
            "connect to the MySQL server"
        );
        let prefix_ctx = PolishContext {
            draft_prefix: Some("run the database ".into()),
            ..default_ctx
        };
        assert_eq!(polish_locally("sequel", &prefix_ctx), "SQL");
    }

    #[test]
    fn shout_case_messages_do_not_corrupt_prose_but_tech_acronyms_restore() {
        let ctx = PolishContext {
            recent_messages: vec![PolishMessageContext {
                sender: Some("ops".into()),
                body: "THIS IS NOT READY and BLOCKED — check JSON, FTS5, and MAX_RAW_TEXT_BYTES"
                    .into(),
            }],
            open_items: vec!["URGENT fix WAL replay".into()],
            ..Default::default()
        };
        assert_eq!(
            polish_locally("it is not ready and still blocked and urgent", &ctx),
            "it is not ready and still blocked and urgent"
        );
        assert_eq!(
            polish_locally("parse json with fts5, wal, and max_raw_text_bytes", &ctx),
            "parse JSON with FTS5, WAL, and MAX_RAW_TEXT_BYTES"
        );
    }

    #[test]
    fn maine_sentence_start_casing_and_street_landmark_guards() {
        let ctx = PolishContext {
            candidates: vec!["main".into()],
            ..Default::default()
        };
        assert_eq!(
            polish_locally("Maine branch is green", &ctx),
            "Main branch is green"
        );
        assert_eq!(
            polish_locally("CI passed. Maine branch is green.", &ctx),
            "CI passed. Main branch is green."
        );
        for geo in [
            "walking on Maine Street",
            "driving down Maine Avenue",
            "eating Maine lobster by the harbor",
            "my Maine coon cat",
            "sailing along the Maine coast",
            "sunset on the Maine shore",
        ] {
            assert_eq!(polish_locally(geo, &ctx), geo);
        }
    }
}
