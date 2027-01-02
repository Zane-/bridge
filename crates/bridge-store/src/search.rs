//! Scalable hybrid `FTS5` + fuzzy search over chat channels, forum threads, and thread replies.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use bridge_core::{
    BridgeResult, ChatSearchHit, ChatSearchQuery, DEFAULT_SEARCH_LIMIT, MAX_SEARCH_LIMIT,
    SENDTO_EXTERNAL_REF_PREFIX, SearchHitKind, SearchScope, THREAD_OP_EXTERNAL_REF_PREFIX,
    THREAD_TAG_GOAL_DRAFT,
};
use rusqlite::{Connection, types::Value};

use crate::helpers::map_sqlite_err;

const FTS_THREAD_CANDIDATE_LIMIT: i64 = 60;
const FTS_MESSAGE_CANDIDATE_LIMIT: i64 = 80;
const FUZZY_THREAD_SCAN_LIMIT: i64 = 300;
const FUZZY_MESSAGE_SCAN_LIMIT: i64 = 1200;
const MAX_RETURNED_BODY_CHARS: usize = 600;

struct SearchAccumulator<'a> {
    conn: &'a Connection,
    project_slug: Option<&'a str>,
    scope: SearchScope,
    tokens: &'a [String],
    display_map: &'a BTreeMap<String, String>,
    hits: Vec<ChatSearchHit>,
    seen_threads: BTreeSet<String>,
    seen_seqs: BTreeSet<i64>,
}

impl SearchAccumulator<'_> {
    fn push_unique(&mut self, hit: ChatSearchHit) {
        if let Some(seq) = hit.seq {
            if self.seen_seqs.insert(seq) {
                self.hits.push(hit);
            }
        } else if let Some(tid) = hit.thread_id.as_ref()
            && self.seen_threads.insert(tid.clone())
        {
            self.hits.push(hit);
        }
    }

    fn collect_seq_hits(&mut self) -> BridgeResult<()> {
        for tok in self.tokens {
            let bare = tok.strip_prefix('#').unwrap_or(tok);
            if !bare.is_empty()
                && bare.bytes().all(|b| b.is_ascii_digit())
                && let Ok(seq) = bare.parse::<i64>()
                && let Some(hit) = lookup_message_by_seq(
                    self.conn,
                    seq,
                    self.project_slug,
                    self.scope,
                    self.display_map,
                )?
            {
                self.push_unique(hit);
            }
        }
        Ok(())
    }

    fn collect_fts_hits(&mut self) -> BridgeResult<()> {
        let Some(fts_expr) = build_fts_prefix_query(self.tokens) else {
            return Ok(());
        };
        if matches!(self.scope, SearchScope::All | SearchScope::Threads) {
            for hit in search_threads_fts(
                self.conn,
                &fts_expr,
                self.project_slug,
                self.tokens,
                self.display_map,
            )? {
                self.push_unique(hit);
            }
        }
        for hit in search_messages_fts(
            self.conn,
            &fts_expr,
            self.project_slug,
            self.scope,
            self.tokens,
            self.display_map,
        )? {
            self.push_unique(hit);
        }
        Ok(())
    }

    fn collect_fuzzy_fallback_hits(&mut self) -> BridgeResult<()> {
        if matches!(self.scope, SearchScope::All | SearchScope::Threads) {
            for hit in search_threads_fuzzy_recent(
                self.conn,
                self.project_slug,
                self.tokens,
                &self.seen_threads,
                self.display_map,
            )? {
                self.push_unique(hit);
            }
        }
        for hit in search_messages_fuzzy_recent(
            self.conn,
            self.project_slug,
            self.scope,
            self.tokens,
            &self.seen_seqs,
            self.display_map,
        )? {
            self.push_unique(hit);
        }
        Ok(())
    }
}

/// Executes a scalable hybrid search across forum threads, thread replies, and chat channels:
/// 1. `O(1)` primary-key `#seq` lookup when numeric tokens are present.
/// 2. `O(log N)` `SQLite` `FTS5` prefix `MATCH` with `BM25` weighting across `threads_fts` and `messages_fts`.
/// 3. Bounded recent-window fuzzy subsequence / mid-word substring fallback when `FTS5` yields fewer than `limit` hits.
pub(crate) fn search_chat(
    conn: &Connection,
    query: &ChatSearchQuery,
) -> BridgeResult<Vec<ChatSearchHit>> {
    let raw = query.query.trim();
    if raw.is_empty() {
        return Ok(Vec::new());
    }

    let limit = if query.limit == 0 {
        DEFAULT_SEARCH_LIMIT
    } else {
        query.limit.min(MAX_SEARCH_LIMIT)
    };

    let project_slug = query
        .project_slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let tokens: Vec<String> = raw
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return Ok(Vec::new());
    }

    let display_map = load_agent_display_names(conn)?;
    let mut acc = SearchAccumulator {
        conn,
        project_slug: project_slug.as_deref(),
        scope: query.scope,
        tokens: &tokens,
        display_map: &display_map,
        hits: Vec::new(),
        seen_threads: BTreeSet::new(),
        seen_seqs: BTreeSet::new(),
    };

    acc.collect_seq_hits()?;
    acc.collect_fts_hits()?;
    if acc.hits.len() < limit {
        acc.collect_fuzzy_fallback_hits()?;
    }

    acc.hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| b.seq.cmp(&a.seq))
            .then_with(|| a.thread_id.cmp(&b.thread_id))
    });
    acc.hits.truncate(limit);
    Ok(acc.hits)
}

fn load_agent_display_names(conn: &Connection) -> BridgeResult<BTreeMap<String, String>> {
    let mut stmt = conn
        .prepare("SELECT agent_id, display_name FROM agents")
        .map_err(|err| map_sqlite_err("prepare agent display lookup", &err))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|err| map_sqlite_err("query agent display lookup", &err))?;

    let mut map = BTreeMap::new();
    for row in rows {
        let (agent_id, display_name) =
            row.map_err(|err| map_sqlite_err("read agent display row", &err))?;
        let trimmed = display_name.trim();
        if !trimmed.is_empty() {
            map.insert(agent_id.to_ascii_lowercase(), trimmed.to_string());
        }
    }
    Ok(map)
}

fn resolve_display(display_map: &BTreeMap<String, String>, author_id: &str) -> Option<String> {
    display_map.get(&author_id.to_ascii_lowercase()).cloned()
}

/// Builds a syntax-safe `FTS5` prefix `MATCH` expression from raw query tokens.
/// Returns `None` if no alphanumeric `FTS5` tokens can be extracted.
fn build_fts_prefix_query(tokens: &[String]) -> Option<String> {
    let mut parts = Vec::new();
    for raw in tokens {
        let cleaned = raw.trim_start_matches(['#', '@']);
        for piece in cleaned.split(|c: char| !c.is_alphanumeric()) {
            if !piece.is_empty() {
                parts.push(format!("\"{piece}\"*"));
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" AND "))
    }
}

fn lookup_message_by_seq(
    conn: &Connection,
    seq: i64,
    project_slug: Option<&str>,
    scope: SearchScope,
    display_map: &BTreeMap<String, String>,
) -> BridgeResult<Option<ChatSearchHit>> {
    let op_prefix = format!("{THREAD_OP_EXTERNAL_REF_PREFIX}%");
    let sendto_prefix = format!("{SENDTO_EXTERNAL_REF_PREFIX}%");
    let mut sql = String::from(
        "SELECT m.seq, m.project_slug, m.channel, m.author_id, m.body, m.pinned, m.created_at,
                t.id, t.title
         FROM messages m
         LEFT JOIN forum_threads t
           ON m.channel LIKE 'thread:%' AND t.id = substr(m.channel, 8)
         WHERE m.seq = ?1
           AND m.channel NOT LIKE 'item:%'
           AND m.channel NOT LIKE 'subagent:%'
           AND COALESCE(m.external_ref, '') NOT LIKE ?2
           AND COALESCE(m.external_ref, '') NOT LIKE ?3
           AND (t.id IS NULL OR NOT EXISTS (SELECT 1 FROM json_each(t.tags_json) WHERE LOWER(value) = ?4))",
    );
    let mut values: Vec<Value> = vec![
        Value::Integer(seq),
        Value::Text(op_prefix),
        Value::Text(sendto_prefix),
        Value::Text(THREAD_TAG_GOAL_DRAFT.to_string()),
    ];

    if let Some(slug) = project_slug {
        sql.push_str(" AND m.project_slug = ?5");
        values.push(Value::Text(slug.to_string()));
    }
    match scope {
        SearchScope::All => {}
        SearchScope::Channels => sql.push_str(" AND m.channel NOT LIKE 'thread:%'"),
        SearchScope::Threads => sql.push_str(" AND m.channel LIKE 'thread:%'"),
    }

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare seq search lookup", &err))?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(values))
        .map_err(|err| map_sqlite_err("query seq search lookup", &err))?;

    if let Some(row) = rows
        .next()
        .map_err(|err| map_sqlite_err("read seq search row", &err))?
    {
        return Ok(Some(decode_message_hit(row, 420.0, display_map)?));
    }
    Ok(None)
}

fn search_threads_fts(
    conn: &Connection,
    fts_expr: &str,
    project_slug: Option<&str>,
    tokens: &[String],
    display_map: &BTreeMap<String, String>,
) -> BridgeResult<Vec<ChatSearchHit>> {
    let mut sql = String::from(
        "SELECT t.id, t.project_slug, t.title, t.category, t.body, t.author_id,
                t.pinned, t.tags_json, t.reply_count, t.last_activity_at,
                bm25(threads_fts, 4.0, 1.0, 2.0, 1.5, 1.2) AS rank
         FROM threads_fts
         JOIN forum_threads t ON t.rowid = threads_fts.rowid
         WHERE threads_fts MATCH ?1
           AND NOT EXISTS (SELECT 1 FROM json_each(t.tags_json) WHERE LOWER(value) = ?2)",
    );
    let mut values: Vec<Value> = vec![
        Value::Text(fts_expr.to_string()),
        Value::Text(THREAD_TAG_GOAL_DRAFT.to_string()),
    ];
    if let Some(slug) = project_slug {
        sql.push_str(" AND t.project_slug = ?3");
        values.push(Value::Text(slug.to_string()));
    }
    sql.push_str(" ORDER BY rank ASC, t.last_activity_at DESC LIMIT ?");
    values.push(Value::Integer(FTS_THREAD_CANDIDATE_LIMIT));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare threads FTS search", &err))?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(values))
        .map_err(|err| map_sqlite_err("query threads FTS search", &err))?;

    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| map_sqlite_err("read threads FTS row", &err))?
    {
        let rank: f64 = row
            .get(10)
            .map_err(|err| map_sqlite_err("read threads FTS bm25 rank", &err))?;
        // BM25 returns more-negative scores for better matches; convert to positive score.
        let base_score = 220.0 + (-rank).clamp(0.0, 120.0);
        let mut hit = decode_thread_hit(row, base_score, display_map)?;
        // Add subtle exact-title / boundary boost so title hits rank above body-only hits.
        let title_lower = hit
            .thread_title
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        for tok in tokens {
            let clean = tok.trim_start_matches(['#', '@']);
            if !clean.is_empty() && title_lower.contains(clean) {
                hit.score += 35.0;
            }
        }
        out.push(hit);
    }
    Ok(out)
}

fn search_messages_fts(
    conn: &Connection,
    fts_expr: &str,
    project_slug: Option<&str>,
    scope: SearchScope,
    tokens: &[String],
    display_map: &BTreeMap<String, String>,
) -> BridgeResult<Vec<ChatSearchHit>> {
    let op_prefix = format!("{THREAD_OP_EXTERNAL_REF_PREFIX}%");
    let sendto_prefix = format!("{SENDTO_EXTERNAL_REF_PREFIX}%");
    let mut sql = String::from(
        "SELECT m.seq, m.project_slug, m.channel, m.author_id, m.body, m.pinned, m.created_at,
                t.id, t.title, bm25(messages_fts, 1.0, 1.5, 1.5) AS rank
         FROM messages_fts
         JOIN messages m ON m.seq = messages_fts.rowid
         LEFT JOIN forum_threads t
           ON m.channel LIKE 'thread:%' AND t.id = substr(m.channel, 8)
         WHERE messages_fts MATCH ?1
           AND m.channel NOT LIKE 'item:%'
           AND m.channel NOT LIKE 'subagent:%'
           AND COALESCE(m.external_ref, '') NOT LIKE ?2
           AND COALESCE(m.external_ref, '') NOT LIKE ?3
           AND (t.id IS NULL OR NOT EXISTS (SELECT 1 FROM json_each(t.tags_json) WHERE LOWER(value) = ?4))",
    );
    let mut values: Vec<Value> = vec![
        Value::Text(fts_expr.to_string()),
        Value::Text(op_prefix),
        Value::Text(sendto_prefix),
        Value::Text(THREAD_TAG_GOAL_DRAFT.to_string()),
    ];

    if let Some(slug) = project_slug {
        sql.push_str(" AND m.project_slug = ?5");
        values.push(Value::Text(slug.to_string()));
    }
    match scope {
        SearchScope::All => {}
        SearchScope::Channels => sql.push_str(" AND m.channel NOT LIKE 'thread:%'"),
        SearchScope::Threads => sql.push_str(" AND m.channel LIKE 'thread:%'"),
    }
    sql.push_str(" ORDER BY rank ASC, m.seq DESC LIMIT ?");
    values.push(Value::Integer(FTS_MESSAGE_CANDIDATE_LIMIT));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare messages FTS search", &err))?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(values))
        .map_err(|err| map_sqlite_err("query messages FTS search", &err))?;

    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| map_sqlite_err("read messages FTS row", &err))?
    {
        let rank: f64 = row
            .get(9)
            .map_err(|err| map_sqlite_err("read messages FTS bm25 rank", &err))?;
        let base_score = 190.0 + (-rank).clamp(0.0, 120.0);
        let mut hit = decode_message_hit(row, base_score, display_map)?;
        let ch_lower = hit
            .channel
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        for tok in tokens {
            let clean = tok.trim_start_matches('#');
            if !clean.is_empty() && ch_lower == clean {
                hit.score += 25.0;
            }
        }
        out.push(hit);
    }
    Ok(out)
}

fn search_threads_fuzzy_recent(
    conn: &Connection,
    project_slug: Option<&str>,
    tokens: &[String],
    seen_threads: &BTreeSet<String>,
    display_map: &BTreeMap<String, String>,
) -> BridgeResult<Vec<ChatSearchHit>> {
    let mut sql = String::from(
        "SELECT t.id, t.project_slug, t.title, t.category, t.body, t.author_id,
                t.pinned, t.tags_json, t.reply_count, t.last_activity_at
         FROM forum_threads t
         WHERE NOT EXISTS (SELECT 1 FROM json_each(t.tags_json) WHERE LOWER(value) = ?1)",
    );
    let mut values: Vec<Value> = vec![Value::Text(THREAD_TAG_GOAL_DRAFT.to_string())];
    if let Some(slug) = project_slug {
        sql.push_str(" AND t.project_slug = ?2");
        values.push(Value::Text(slug.to_string()));
    }
    sql.push_str(" ORDER BY t.last_activity_at DESC LIMIT ?");
    values.push(Value::Integer(FUZZY_THREAD_SCAN_LIMIT));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare recent threads fuzzy scan", &err))?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(values))
        .map_err(|err| map_sqlite_err("query recent threads fuzzy scan", &err))?;

    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| map_sqlite_err("read recent threads fuzzy row", &err))?
    {
        let id: String = row
            .get(0)
            .map_err(|err| map_sqlite_err("read thread id", &err))?;
        if seen_threads.contains(&id) {
            continue;
        }
        let hit = decode_thread_hit(row, 0.0, display_map)?;
        let fields = [
            (hit.thread_title.as_deref().unwrap_or_default(), 35.0),
            (hit.category.as_deref().unwrap_or_default(), 18.0),
            (hit.author_id.as_str(), 15.0),
            (hit.author_display.as_deref().unwrap_or_default(), 15.0),
            (hit.body.as_str(), 0.0),
        ];
        let tags_joined = hit.tags.join(" ");
        if let Some(score) = score_tokens_across_fields(tokens, &fields, &tags_joined) {
            let mut scored = hit;
            scored.score = score;
            out.push(scored);
        }
    }
    Ok(out)
}

fn search_messages_fuzzy_recent(
    conn: &Connection,
    project_slug: Option<&str>,
    scope: SearchScope,
    tokens: &[String],
    seen_seqs: &BTreeSet<i64>,
    display_map: &BTreeMap<String, String>,
) -> BridgeResult<Vec<ChatSearchHit>> {
    let op_prefix = format!("{THREAD_OP_EXTERNAL_REF_PREFIX}%");
    let sendto_prefix = format!("{SENDTO_EXTERNAL_REF_PREFIX}%");
    let mut sql = String::from(
        "SELECT m.seq, m.project_slug, m.channel, m.author_id, m.body, m.pinned, m.created_at,
                t.id, t.title
         FROM messages m
         LEFT JOIN forum_threads t
           ON m.channel LIKE 'thread:%' AND t.id = substr(m.channel, 8)
         WHERE m.channel NOT LIKE 'item:%'
           AND m.channel NOT LIKE 'subagent:%'
           AND COALESCE(m.external_ref, '') NOT LIKE ?1
           AND COALESCE(m.external_ref, '') NOT LIKE ?2
           AND (t.id IS NULL OR NOT EXISTS (SELECT 1 FROM json_each(t.tags_json) WHERE LOWER(value) = ?3))",
    );
    let mut values: Vec<Value> = vec![
        Value::Text(op_prefix),
        Value::Text(sendto_prefix),
        Value::Text(THREAD_TAG_GOAL_DRAFT.to_string()),
    ];

    if let Some(slug) = project_slug {
        sql.push_str(" AND m.project_slug = ?4");
        values.push(Value::Text(slug.to_string()));
    }
    match scope {
        SearchScope::All => {}
        SearchScope::Channels => sql.push_str(" AND m.channel NOT LIKE 'thread:%'"),
        SearchScope::Threads => sql.push_str(" AND m.channel LIKE 'thread:%'"),
    }
    sql.push_str(" ORDER BY m.seq DESC LIMIT ?");
    values.push(Value::Integer(FUZZY_MESSAGE_SCAN_LIMIT));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare recent messages fuzzy scan", &err))?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(values))
        .map_err(|err| map_sqlite_err("query recent messages fuzzy scan", &err))?;

    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| map_sqlite_err("read recent messages fuzzy row", &err))?
    {
        let seq: i64 = row
            .get(0)
            .map_err(|err| map_sqlite_err("read message seq", &err))?;
        if seen_seqs.contains(&seq) {
            continue;
        }
        let hit = decode_message_hit(row, 0.0, display_map)?;
        let channel_label = hit
            .channel
            .as_deref()
            .filter(|c| !c.starts_with("thread:"))
            .unwrap_or_default();
        let fields = [
            (hit.thread_title.as_deref().unwrap_or_default(), 20.0),
            (channel_label, 18.0),
            (hit.author_id.as_str(), 15.0),
            (hit.author_display.as_deref().unwrap_or_default(), 15.0),
            (hit.body.as_str(), 0.0),
        ];
        if let Some(score) = score_tokens_across_fields(tokens, &fields, "") {
            let mut scored = hit;
            scored.score = score;
            out.push(scored);
        }
    }
    Ok(out)
}

fn decode_thread_hit(
    row: &rusqlite::Row<'_>,
    score: f64,
    display_map: &BTreeMap<String, String>,
) -> BridgeResult<ChatSearchHit> {
    let id: String = row
        .get(0)
        .map_err(|err| map_sqlite_err("read thread.id", &err))?;
    let project_slug: String = row
        .get(1)
        .map_err(|err| map_sqlite_err("read thread.project_slug", &err))?;
    let title: String = row
        .get(2)
        .map_err(|err| map_sqlite_err("read thread.title", &err))?;
    let category: String = row
        .get(3)
        .map_err(|err| map_sqlite_err("read thread.category", &err))?;
    let body: String = row
        .get(4)
        .map_err(|err| map_sqlite_err("read thread.body", &err))?;
    let author_id: String = row
        .get(5)
        .map_err(|err| map_sqlite_err("read thread.author_id", &err))?;
    let pinned_i: i64 = row
        .get(6)
        .map_err(|err| map_sqlite_err("read thread.pinned", &err))?;
    let tags_json: String = row
        .get(7)
        .map_err(|err| map_sqlite_err("read thread.tags_json", &err))?;
    let reply_count: i64 = row
        .get(8)
        .map_err(|err| map_sqlite_err("read thread.reply_count", &err))?;
    let last_activity_at: String = row
        .get(9)
        .map_err(|err| map_sqlite_err("read thread.last_activity_at", &err))?;
    let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();

    Ok(ChatSearchHit {
        kind: SearchHitKind::Thread,
        project_slug,
        score,
        channel: Some(format!("thread:{id}")),
        seq: None,
        thread_id: Some(id),
        thread_title: Some(title),
        category: Some(category),
        tags,
        author_display: resolve_display(display_map, &author_id),
        author_id,
        body: truncate_excerpt(&body),
        created_at: last_activity_at,
        reply_count: Some(reply_count),
        pinned: pinned_i != 0,
    })
}

fn decode_message_hit(
    row: &rusqlite::Row<'_>,
    score: f64,
    display_map: &BTreeMap<String, String>,
) -> BridgeResult<ChatSearchHit> {
    let seq: i64 = row
        .get(0)
        .map_err(|err| map_sqlite_err("read message.seq", &err))?;
    let project_slug: String = row
        .get(1)
        .map_err(|err| map_sqlite_err("read message.project_slug", &err))?;
    let channel: String = row
        .get(2)
        .map_err(|err| map_sqlite_err("read message.channel", &err))?;
    let author_id: String = row
        .get(3)
        .map_err(|err| map_sqlite_err("read message.author_id", &err))?;
    let body: String = row
        .get(4)
        .map_err(|err| map_sqlite_err("read message.body", &err))?;
    let pinned_i: i64 = row
        .get(5)
        .map_err(|err| map_sqlite_err("read message.pinned", &err))?;
    let created_at: String = row
        .get(6)
        .map_err(|err| map_sqlite_err("read message.created_at", &err))?;
    let joined_thread_id: Option<String> = row
        .get(7)
        .map_err(|err| map_sqlite_err("read joined thread.id", &err))?;
    let joined_thread_title: Option<String> = row
        .get(8)
        .map_err(|err| map_sqlite_err("read joined thread.title", &err))?;

    let is_thread_reply = channel.starts_with("thread:");
    let thread_id = if is_thread_reply {
        joined_thread_id.or_else(|| channel.strip_prefix("thread:").map(ToString::to_string))
    } else {
        None
    };

    Ok(ChatSearchHit {
        kind: if is_thread_reply {
            SearchHitKind::ThreadReply
        } else {
            SearchHitKind::ChannelMessage
        },
        project_slug,
        score,
        channel: Some(channel),
        seq: Some(seq),
        thread_id,
        thread_title: if is_thread_reply {
            joined_thread_title
        } else {
            None
        },
        category: None,
        tags: Vec::new(),
        author_display: resolve_display(display_map, &author_id),
        author_id,
        body: truncate_excerpt(&body),
        created_at,
        reply_count: None,
        pinned: pinned_i != 0,
    })
}

fn truncate_excerpt(body: &str) -> String {
    if body.chars().count() <= MAX_RETURNED_BODY_CHARS {
        return body.to_string();
    }
    let mut out: String = body.chars().take(MAX_RETURNED_BODY_CHARS).collect();
    out.push('…');
    out
}

fn score_tokens_across_fields(
    tokens: &[String],
    fields: &[(&str, f64)],
    extra_tags: &str,
) -> Option<f64> {
    let mut total = 0.0;
    for raw_tok in tokens {
        let tok = raw_tok.trim_start_matches(['#', '@']);
        if tok.is_empty() {
            continue;
        }
        let mut best: Option<f64> = None;
        for (text, bonus) in fields {
            if let Some(s) = score_token_fuzzy(tok, text) {
                let candidate = s + *bonus;
                if best.is_none_or(|b| candidate > b) {
                    best = Some(candidate);
                }
            }
        }
        if !extra_tags.is_empty()
            && let Some(s) = score_token_fuzzy(tok, extra_tags)
        {
            let candidate = s + 20.0;
            if best.is_none_or(|b| candidate > b) {
                best = Some(candidate);
            }
        }
        total += best?;
    }
    if total > 0.0 { Some(total) } else { None }
}

/// Fast boundary-aware substring + subsequence fuzzy scorer for a lowercase token against `haystack`.
fn score_token_fuzzy(token_lower: &str, haystack: &str) -> Option<f64> {
    if token_lower.is_empty() || haystack.is_empty() {
        return None;
    }
    let hay_lower = haystack.to_ascii_lowercase();
    if let Some(idx) = hay_lower.find(token_lower) {
        let mut score =
            110.0 + f64::from(u32::try_from(token_lower.len().min(32)).unwrap_or(32)) * 4.0;
        if idx == 0 {
            score += 24.0;
        } else if !hay_lower.as_bytes()[idx - 1].is_ascii_alphanumeric() {
            score += 18.0;
        }
        return Some(score);
    }

    // Subsequence fuzzy fallback (require >= 2 ASCII chars so single letters don't flood results).
    let tok_bytes = token_lower.as_bytes();
    if tok_bytes.len() < 2 {
        return None;
    }
    let hay_bytes = hay_lower.as_bytes();
    let mut qi = 0usize;
    let mut first_idx = 0usize;
    let mut last_idx = 0usize;
    let mut consecutive = 0u32;
    let mut score = 0.0_f64;

    for (i, &b) in hay_bytes.iter().enumerate() {
        if b == tok_bytes[qi] {
            if qi == 0 {
                first_idx = i;
            }
            if qi > 0 && i == last_idx + 1 {
                consecutive += 1;
                score += 10.0 + f64::from(consecutive) * 3.0;
            } else {
                consecutive = 0;
                score += 4.0;
                if i == 0 || !hay_bytes[i - 1].is_ascii_alphanumeric() {
                    score += 10.0;
                }
            }
            if qi > 0 {
                let gap = (i - last_idx - 1).min(16);
                score -= f64::from(u32::try_from(gap).unwrap_or(16));
            }
            last_idx = i;
            qi += 1;
            if qi == tok_bytes.len() {
                break;
            }
        }
    }

    if qi < tok_bytes.len() {
        return None;
    }
    let span = last_idx - first_idx + 1;
    let max_span = (tok_bytes.len() * 6).max(36);
    if span > max_span {
        return None;
    }
    Some(score.max(10.0))
}
