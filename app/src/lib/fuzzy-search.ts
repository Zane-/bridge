import { isGoalDraftSessionThread } from '@/lib/agent-prompt-creators';

export interface FuzzySnippetSegment {
  text: string;
  matched: boolean;
}

export interface ThreadSearchCandidate {
  key: string;
  seq: number | null;
  /** `-1` for the opening post, `0..N-1` for the index in `replies`. */
  replyIndex: number;
  isOpeningPost: boolean;
  authorId: string;
  authorName: string;
  avatarUrl?: string | null;
  createdAt: string;
  body: string;
}

export interface ThreadSearchMatch {
  candidate: ThreadSearchCandidate;
  score: number;
  snippet: FuzzySnippetSegment[];
}

interface MatchSpan {
  start: number;
  end: number;
}

function isWordBoundary(text: string, index: number): boolean {
  if (index <= 0) return true;
  const prev = text.charCodeAt(index - 1);
  // Treat whitespace and punctuation as boundaries.
  return !(
    (prev >= 48 && prev <= 57) ||
    (prev >= 65 && prev <= 90) ||
    (prev >= 97 && prev <= 122)
  );
}

/**
 * Scores a single token against `haystack` (already normalized to single-line text).
 * Prefers exact substring matches (especially on word boundaries), with fuzzy subsequence fallback.
 */
function scoreTokenInText(
  tokenLower: string,
  haystack: string,
  haystackLower: string,
): { score: number; indices: number[] } | null {
  if (!tokenLower) return null;

  // 1. Fast exact substring search (choose the best boundary-aligned occurrence if multiple).
  let bestSubIdx = -1;
  let bestSubScore = -1;
  let searchFrom = 0;
  while (searchFrom <= haystackLower.length - tokenLower.length) {
    const idx = haystackLower.indexOf(tokenLower, searchFrom);
    if (idx === -1) break;
    let s = 120 + tokenLower.length * 6;
    if (idx === 0) s += 30;
    else if (isWordBoundary(haystack, idx)) s += 22;
    if (isWordBoundary(haystack, idx + tokenLower.length)) s += 10;
    if (s > bestSubScore) {
      bestSubScore = s;
      bestSubIdx = idx;
    }
    searchFrom = idx + 1;
    // Cap scan on very long messages once we find a word-boundary hit.
    if (isWordBoundary(haystack, idx) && searchFrom > 240) break;
  }

  if (bestSubIdx !== -1) {
    const indices: number[] = [];
    for (let i = 0; i < tokenLower.length; i += 1) {
      indices.push(bestSubIdx + i);
    }
    return { score: bestSubScore, indices };
  }

  // 2. Fuzzy subsequence fallback (requires >= 2 chars so single letters don't spam noise).
  if (tokenLower.length < 2) return null;

  let qi = 0;
  let lastMatch = -2;
  let consecutive = 0;
  let score = 0;
  const indices: number[] = [];

  for (let i = 0; i < haystackLower.length && qi < tokenLower.length; i += 1) {
    if (haystackLower[i] === tokenLower[qi]) {
      indices.push(i);
      if (i === lastMatch + 1) {
        consecutive += 1;
        score += 12 + consecutive * 4;
      } else {
        consecutive = 0;
        score += 5;
        if (isWordBoundary(haystack, i)) score += 12;
      }
      if (lastMatch >= 0) {
        const gap = i - lastMatch - 1;
        score -= Math.min(gap, 18);
      }
      lastMatch = i;
      qi += 1;
    }
  }

  if (qi < tokenLower.length) return null;

  // Reject wildly scattered fuzzy matches across huge paragraphs.
  const span = indices[indices.length - 1] - indices[0] + 1;
  if (span > Math.max(tokenLower.length * 7, 44)) {
    return null;
  }

  return { score: Math.max(10, score), indices };
}

function buildHighlightedSnippet(
  flatBody: string,
  matchedBodyIndices: number[],
  maxChars = 116,
): FuzzySnippetSegment[] {
  if (!flatBody) return [];
  const uniqueSorted = Array.from(new Set(matchedBodyIndices))
    .filter((idx) => idx >= 0 && idx < flatBody.length)
    .sort((a, b) => a - b);

  let windowStart = 0;
  let windowEnd = Math.min(flatBody.length, maxChars);

  if (uniqueSorted.length > 0) {
    const anchor = uniqueSorted[0];
    windowStart = Math.max(0, anchor - 28);
    windowEnd = Math.min(flatBody.length, windowStart + maxChars);
    if (windowEnd === flatBody.length) {
      windowStart = Math.max(0, windowEnd - maxChars);
    }
    // Snap windowStart forward to a word boundary when clipping the prefix.
    if (windowStart > 0) {
      const nextSpace = flatBody.indexOf(' ', windowStart);
      if (nextSpace !== -1 && nextSpace < anchor && nextSpace - windowStart <= 14) {
        windowStart = nextSpace + 1;
      }
    }
  }

  const sliced = flatBody.slice(windowStart, windowEnd);
  const spans: MatchSpan[] = [];
  for (const idx of uniqueSorted) {
    if (idx < windowStart || idx >= windowEnd) continue;
    const rel = idx - windowStart;
    const prev = spans[spans.length - 1];
    if (prev && prev.end === rel) {
      prev.end = rel + 1;
    } else {
      spans.push({ start: rel, end: rel + 1 });
    }
  }

  const segments: FuzzySnippetSegment[] = [];
  if (windowStart > 0) {
    segments.push({ text: '…', matched: false });
  }

  let cursor = 0;
  for (const span of spans) {
    if (span.start > cursor) {
      segments.push({ text: sliced.slice(cursor, span.start), matched: false });
    }
    segments.push({ text: sliced.slice(span.start, span.end), matched: true });
    cursor = span.end;
  }
  if (cursor < sliced.length) {
    segments.push({ text: sliced.slice(cursor), matched: false });
  }
  if (windowEnd < flatBody.length) {
    segments.push({ text: '…', matched: false });
  }

  return segments;
}

/**
 * Fuzzy-searches a thread's opening post and replies across `#seq`, author name/id, and body text.
 * Supports multi-word queries where every token must match somewhere in the message.
 */
export function fuzzySearchThread(
  candidates: ThreadSearchCandidate[],
  rawQuery: string,
  limit = 25,
): ThreadSearchMatch[] {
  const trimmed = rawQuery.trim();
  if (!trimmed) return [];

  const tokens = trimmed
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean);
  if (tokens.length === 0) return [];

  const results: ThreadSearchMatch[] = [];

  for (const candidate of candidates) {
    const flatBody = candidate.body.replace(/\s+/g, ' ').trim();
    const flatBodyLower = flatBody.toLowerCase();
    const seqTag = candidate.seq !== null ? `#${candidate.seq}` : '';
    const authorCombined = `${candidate.authorName} ${candidate.authorId}`.trim();
    const authorLower = authorCombined.toLowerCase();

    let totalScore = 0;
    const matchedBodyIndices: number[] = [];
    let allTokensMatched = true;

    for (const token of tokens) {
      let bestTokenScore = -1;
      let tokenBodyIndices: number[] | null = null;

      // Exact or prefix #seq lookup (e.g. "#443" or "443")
      if (seqTag) {
        const bareToken = token.startsWith('#') ? token.slice(1) : token;
        if (bareToken && /^\d+$/.test(bareToken)) {
          const seqStr = String(candidate.seq);
          if (seqStr === bareToken) {
            bestTokenScore = Math.max(bestTokenScore, 260);
          } else if (seqStr.startsWith(bareToken)) {
            bestTokenScore = Math.max(bestTokenScore, 140);
          }
        }
      }

      // Author match
      const authorHit = scoreTokenInText(token, authorCombined, authorLower);
      if (authorHit) {
        bestTokenScore = Math.max(bestTokenScore, authorHit.score + 15);
      }

      // Body match
      const bodyHit = scoreTokenInText(token, flatBody, flatBodyLower);
      if (bodyHit) {
        if (bodyHit.score >= bestTokenScore) {
          bestTokenScore = bodyHit.score;
          tokenBodyIndices = bodyHit.indices;
        } else if (!tokenBodyIndices) {
          // Even when author/#seq scored higher, still highlight body hits in the snippet.
          tokenBodyIndices = bodyHit.indices;
        }
      }

      if (bestTokenScore < 0) {
        allTokensMatched = false;
        break;
      }

      totalScore += bestTokenScore;
      if (tokenBodyIndices) {
        matchedBodyIndices.push(...tokenBodyIndices);
      }
    }

    if (!allTokensMatched) continue;

    // Slight recency tie-breaker so newer replies rank slightly above identical older matches.
    const seqBonus = candidate.seq !== null ? Math.min(candidate.seq / 10000, 1) : 0;
    results.push({
      candidate,
      score: totalScore + seqBonus,
      snippet: buildHighlightedSnippet(flatBody, matchedBodyIndices),
    });
  }

  results.sort((a, b) => {
    if (b.score !== a.score) return b.score - a.score;
    return (b.candidate.seq ?? -1) - (a.candidate.seq ?? -1);
  });

  return results.slice(0, limit);
}

/**
 * Highlights query matches inside a short title or body excerpt using the same
 * boundary-aware substring + fuzzy subsequence matcher.
 */
export function highlightQuerySnippet(
  text: string,
  rawQuery: string,
  maxChars = 116,
): FuzzySnippetSegment[] {
  const flat = text.replace(/\s+/g, ' ').trim();
  if (!flat) return [];
  const tokens = rawQuery
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .map((t) => t.replace(/^[#@]+/, ''))
    .filter(Boolean);
  if (tokens.length === 0) {
    return [{ text: flat.length > maxChars ? `${flat.slice(0, maxChars)}…` : flat, matched: false }];
  }

  const flatLower = flat.toLowerCase();
  const matchedIndices: number[] = [];
  for (const token of tokens) {
    const hit = scoreTokenInText(token, flat, flatLower);
    if (hit) {
      matchedIndices.push(...hit.indices);
    }
  }
  return buildHighlightedSnippet(flat, matchedIndices, maxChars);
}

export interface LocalWorkspaceSearchInput {
  threads: {
    id: string;
    project_slug: string;
    title: string;
    category: string;
    body: string;
    author_id: string;
    pinned?: boolean;
    tags?: string[];
    reply_count?: number;
    last_activity_at?: string;
    created_at: string;
  }[];
  messages: {
    seq: number;
    project_slug: string;
    channel: string;
    author_id: string;
    author_display?: string | null;
    body: string;
    pinned?: boolean;
    external_ref?: string | null;
    created_at: string;
  }[];
  agentsById: Map<string, { display_name?: string | null }>;
  projectSlug?: string;
  rawQuery: string;
  scope: 'all' | 'channels' | 'threads';
  limit?: number;
}

export interface LocalWorkspaceSearchHit {
  kind: 'thread' | 'thread_reply' | 'channel_message';
  project_slug: string;
  score: number;
  channel?: string | null;
  seq?: number | null;
  thread_id?: string | null;
  thread_title?: string | null;
  category?: string | null;
  tags?: string[];
  author_id: string;
  author_display?: string | null;
  body: string;
  created_at: string;
  reply_count?: number | null;
  pinned?: boolean;
}

/**
 * Zero-latency client-side fuzzy pass over hydrated threads and messages so the search
 * dropdown populates on keystroke 1 while the scalable server FTS5 query is in flight.
 */
export function fuzzySearchWorkspaceLocal({
  threads,
  messages,
  agentsById,
  projectSlug,
  rawQuery,
  scope,
  limit = 25,
}: LocalWorkspaceSearchInput): LocalWorkspaceSearchHit[] {
  const trimmed = rawQuery.trim();
  if (!trimmed) return [];

  const tokens = trimmed.toLowerCase().split(/\s+/).filter(Boolean);
  if (tokens.length === 0) return [];

  const threadById = new Map<string, LocalWorkspaceSearchInput['threads'][number]>();
  for (const t of threads) {
    threadById.set(t.id, t);
  }

  const hits: LocalWorkspaceSearchHit[] = [];

  if (scope === 'all' || scope === 'threads') {
    for (const t of threads) {
      if (projectSlug && t.project_slug !== projectSlug) continue;
      if (isGoalDraftSessionThread(t)) continue;
      const authorDisplay = agentsById.get(t.author_id.toLowerCase())?.display_name ?? null;
      const titleFlat = t.title.replace(/\s+/g, ' ').trim();
      const bodyFlat = t.body.replace(/\s+/g, ' ').trim();
      const meta = `${t.category} ${(t.tags ?? []).join(' ')} ${authorDisplay ?? ''} ${t.author_id}`.trim();
      const titleLower = titleFlat.toLowerCase();
      const bodyLower = bodyFlat.toLowerCase();
      const metaLower = meta.toLowerCase();

      let score = 0;
      let ok = true;
      for (const rawTok of tokens) {
        const tok = rawTok.replace(/^[#@]+/, '');
        if (!tok) continue;
        const th = scoreTokenInText(tok, titleFlat, titleLower);
        const mh = scoreTokenInText(tok, meta, metaLower);
        const bh = scoreTokenInText(tok, bodyFlat, bodyLower);
        const best = Math.max(
          th ? th.score + 45 : -1,
          mh ? mh.score + 20 : -1,
          bh ? bh.score : -1,
        );
        if (best < 0) {
          ok = false;
          break;
        }
        score += best;
      }
      if (!ok || score <= 0) continue;
      hits.push({
        kind: 'thread',
        project_slug: t.project_slug,
        score,
        channel: `thread:${t.id}`,
        seq: null,
        thread_id: t.id,
        thread_title: t.title,
        category: t.category,
        tags: t.tags ?? [],
        author_id: t.author_id,
        author_display: authorDisplay,
        body: bodyFlat.slice(0, 600),
        created_at: t.last_activity_at || t.created_at,
        reply_count: t.reply_count ?? 0,
        pinned: Boolean(t.pinned),
      });
    }
  }

  for (const m of messages) {
    if (projectSlug && m.project_slug !== projectSlug) continue;
    if (!m.channel || m.channel.startsWith('item:')) continue;
    if (
      m.external_ref &&
      (m.external_ref.startsWith('thread_op:') || m.external_ref.startsWith('sendto:'))
    ) {
      continue;
    }
    const isThreadReply = m.channel.startsWith('thread:');
    if (scope === 'channels' && isThreadReply) continue;
    if (scope === 'threads' && !isThreadReply) continue;

    const threadId = isThreadReply ? m.channel.slice('thread:'.length) : null;
    const parentThread = threadId ? threadById.get(threadId) : undefined;
    if (isThreadReply && isGoalDraftSessionThread(parentThread)) continue;
    const authorDisplay =
      m.author_display || agentsById.get(m.author_id.toLowerCase())?.display_name || null;
    const bodyFlat = m.body.replace(/\s+/g, ' ').trim();
    const meta = `${isThreadReply ? parentThread?.title ?? '' : m.channel} ${authorDisplay ?? ''} ${m.author_id}`.trim();
    const bodyLower = bodyFlat.toLowerCase();
    const metaLower = meta.toLowerCase();
    const seqStr = String(m.seq);

    let score = 0;
    let ok = true;
    for (const rawTok of tokens) {
      const bare = rawTok.replace(/^[#@]+/, '');
      if (!bare) continue;
      let best = -1;
      if (/^\d+$/.test(bare)) {
        if (seqStr === bare) best = Math.max(best, 400);
        else if (seqStr.startsWith(bare)) best = Math.max(best, 140);
      }
      const mh = scoreTokenInText(bare, meta, metaLower);
      if (mh) best = Math.max(best, mh.score + 20);
      const bh = scoreTokenInText(bare, bodyFlat, bodyLower);
      if (bh) best = Math.max(best, bh.score);
      if (best < 0) {
        ok = false;
        break;
      }
      score += best;
    }
    if (!ok || score <= 0) continue;

    hits.push({
      kind: isThreadReply ? 'thread_reply' : 'channel_message',
      project_slug: m.project_slug,
      score,
      channel: m.channel,
      seq: m.seq,
      thread_id: threadId,
      thread_title: parentThread?.title ?? null,
      category: null,
      tags: [],
      author_id: m.author_id,
      author_display: authorDisplay,
      body: bodyFlat.slice(0, 600),
      created_at: m.created_at,
      reply_count: null,
      pinned: Boolean(m.pinned),
    });
  }

  hits.sort((a, b) => {
    if (b.score !== a.score) return b.score - a.score;
    return (b.created_at || '').localeCompare(a.created_at || '');
  });
  return hits.slice(0, limit);
}
