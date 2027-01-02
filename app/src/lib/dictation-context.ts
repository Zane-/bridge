export interface DictationAgentHint {
  agent_id: string;
  display_name?: string | null;
}

export interface DictationRecentMessage {
  sender?: string | null;
  body: string;
}

export interface DictationContextInput {
  projectSlug?: string | null;
  projectName?: string | null;
  channel?: string | null;
  draftPrefix?: string | null;
  agents?: readonly DictationAgentHint[];
  recentMessages?: readonly DictationRecentMessage[];
  extraTerms?: readonly string[];
}

export interface DictationContextHints {
  contextualStrings: string[];
  customPhrases: string[];
  spokenAliases: Record<string, string>;
  vocabulary: string[];
}

export interface DictationSegmentAlternative {
  substring: string;
  alternatives: string[];
  confidence?: number;
}

export interface DisambiguateTranscriptOptions {
  context?: DictationContextHints | null;
  alternatives?: readonly string[];
  segments?: readonly DictationSegmentAlternative[];
  draftPrefix?: string;
}

const MAX_CONTEXTUAL_STRINGS = 150, MAX_CUSTOM_PHRASES = 60, MAX_VOCABULARY_TERMS = 260;

const wordSet = (words: string): Set<string> => new Set(words.trim().split(/\s+/));

const CORE_PRIORITY_TERMS = 'main branch|main|rebase|worktree|PR|CI|auto-merge|clippy|Playwright|SSE|MCP|TypeScript|SwiftUI|Expo|Cargo|commit|cherry-pick|merge|branch|deploy|endpoint|localhost|API|SQL|SQLite|cache|async|sync|DAG|pytest'.split('|');
const CORE_SECONDARY_TERMS = 'Rust|React|React Native|Xcode|GitHub|JSON|WebSocket|webhook|middleware|schema|migration|lint|diff|stash|checkout|hotfix|refactor|rollback|staging|CLI|SDK|OAuth|Docker|Kubernetes|Bridge'.split('|');
const BASE_CUSTOM_PHRASES = 'the main branch|on main|merge into main|push to main|rebase onto main|rebase on main|check CI on main|head of main|pull from main|checkout main|create a worktree|enable auto-merge|run clippy|run Playwright|run pytest|clear the cache|cache invalidation|SQL query|SQLite migration|in sync|out of sync|sync with main|async function|task DAG|execution DAG|cherry-pick the commit|review the PR|TypeScript types|SwiftUI view|Cargo test|Expo build|MCP server|SSE stream'.split('|');

const ALIAS_STOPWORDS = wordSet('a an the all everyone me my you your we us our it its he him she her they them this that these those here there now then once home work first last least most best worst random large scale risk ease hand time night noon present length end start top');
const AMBIGUOUS_TARGETS = wordSet('main cache sync sql dag');
const SAFE_ACRONYMS = wordSet('sqlite mcp sse sdk cli api json');
const GENERIC_TECH = wordSet('main test file code node plan push pull head lock view time line base pass fail port rest hook work tree ship land mode call loop task data load read dump pool join feed step edge host');
const TECH_CUES = wordSet('git branch branches main merge merged merging rebase rebased rebasing commit commits push pushed pushing pull pulled pulling checkout cherry worktree worktrees pr prs ci cd pipeline build builds test tests testing pytest playwright clippy cargo rust typescript swiftui expo react node npm api endpoint endpoints server client backend frontend database db sqlite postgres mysql redis query queries schema migration migrations table tables cache cached caching sync synced syncing async await function fn method handler request response http sse mcp websocket localhost deploy deployed deploying release hotfix diff repo repository origin upstream head tip lint warning warnings error errors bug fix debug refactor dag graph node nodes edge edges workflow scheduler task tasks job jobs worker workers agent agents token state store file files code module crate package sdk cli json docker k8s');
const MAINE_RIGHT = wordSet('branch branches ci pr prs build builds pipeline commit commits diff repo repository head tip base ref refs merge tests suite deploy deployment release worktree lock lint clippy checks status ahead behind diverged updated latest sha hash thread loop function file entry entrypoint module package app server crate binary target config view feed channel failing failed passing broken green red');
const MAINE_LEFT = wordSet('push pushed pushing merge merged merging rebase rebased rebasing checkout switch switched pull pulled pulling fetch fetched reset revert reverted diff compare sync synced syncing branch branched fork forked deploy deployed deploying ship shipped land landed backport target targeting committed commit ci pr head tip top latest origin upstream cherry-pick cherry-picked cherry-picking auto-merge');
const MAINE_IN = wordSet('merged landed committed commit ci pr broken failing diff');
const MAINE_PREPS = wordSet('to into onto from off against with of at the');
const CASH_LEFT = wordSet('clear clearing cleared bust busting busted flush flushing flushed invalidate invalidating invalidated warm warming warmed purge purging purged evict evicting stale cold hot redis memory in-memory disk build cargo npm metro expo cdn http browser query kv lru prompt lm model artifact dependency layer response dns page cpu l1 l2 local sqlite sql');
const CASH_RIGHT = wordSet('hit hits miss misses key keys entry entries invalidation layer store storage ttl expiry expiration size bust busting dir directory folder file files path warmup warming control header headers policy table line lines coherency stampede lookup read write aside response responses data result results');
const SQL_CUES = wordSet('query queries statement statements database db table tables schema migration migrations injection server join select insert update delete index transaction wal store storage driver pool client script dump backup trigger column row rows sqlite postgres postgresql mysql raw execute executing syntax clause engine backend layer optimize slow plan command file');
const SYNC_LEFT = wordSet('keep stay get back fall fell falling auto re full live real-time realtime two-way bidirectional background initial force manual git file state data branch repo cloud db store draft scroll clock time out in');
const SYNC_RIGHT = wordSet('up with to from between across back state data files branch branches repo repos git main upstream origin local remote client server store db database cache config settings changes commits messages events status worker workers engine loop job jobs task tasks call calls api mode lock');
const DAG_LEFT = wordSet('task tasks execution dependency dependencies workflow pipeline build job jobs step steps node nodes graph acyclic directed scheduler scheduling run plan commit git causal event swarm agent compute data orchestration');
const DAG_RIGHT = wordSet('node nodes edge edges graph execution scheduler scheduling pipeline workflow cycle cycles acyclic traversal topological dependency dependencies runner engine planner state validation');
const ASYNC_CUES = wordSet('function fn await call calls task tasks job jobs method handler endpoint request code rust typescript js python tokio runtime trait block stream io operation callback promise future worker run loop queue fetch');

const MAINE_NEG_L = /\b(?:portland|bangor|augusta|bar harbor|acadia|new england|state of|coast of|southern|northern|coastal|visiting|visit|vacation|trip|drive|driving|fly|flying|travel|traveling|live|living|moved|moving|born|grew up|weather|university of|governor|senator|based in)\b/i;
const MAINE_NEG_R = /^(?:['’]s)?\s*(?:coon|lobster|street|st\.?|avenue|ave\.?|road|rd\.?|blvd|highway|coast|shore|state|border|woods|island|islands|harbor|bay|vacation|tourism|weather|hotels|beaches|parks)\b/i;
const CASH_NEG = /\b(?:pay|paid|paying|money|dollar|dollars|bank|atm|wallet|register|credit|debit|tip|spend|spent|owe|owed|bills|flow|back|advance|prize|reward|deposit|withdraw|currency|venmo|zelle|coffee|lunch|dinner|rent)\b/i;
const SQL_NEG = /\b(?:movie|film|book|novel|trilogy|prequel|season|episode|franchise|cinema|theater|watched|watch|story|series|remake|reboot|spinoff|box office)\b/i;
const SYNC_NEG = /\b(?:kitchen|bathroom|faucet|drain|pipe|plumbing|dishes|wash|washing|soap|water|basin|boat|ship|titanic|ocean|sea|lake|river|swim|float|bottom|mud|anchor|stone|rock|weight|knees|depths?|heat\s+sink|heatsink)\b/i;
const DAG_NEG = /\b(?:slide|pitch|powerpoint|keynote|presentation|cards|card|poker|tarot|magic|steam|wood|wooden|patio|porch|pool|boat|ship|flight|upper|lower|tape|dj|skateboard|all hands on)\b/i;

const escapeRegExp = (s: string): string => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
const wordsOf = (s: string): string[] => s.toLowerCase().match(/[a-z0-9@][a-z0-9_./-]*/g) ?? [];
const hasAny = (words: readonly string[], set: ReadonlySet<string>): boolean => words.some((w) => set.has(w));
const isSentenceStart = (before: string): boolean => { const t = before.trimEnd(); return !t || /[.!?\n]$/.test(t); };
const nearbyWords = (b: string, a: string, n = 4): string[] => [...wordsOf(b.slice(-48)).slice(-n), ...wordsOf(a.slice(0, 48)).slice(0, n)];

const normalizeSpokenKey = (raw: string): string =>
  raw.replace(/^@+/, '').replace(/([a-z0-9])([A-Z])/g, '$1 $2').replace(/[-_./]+/g, ' ').replace(/[^a-zA-Z0-9\s]/g, ' ').replace(/\s+/g, ' ').trim().toLowerCase();

function addUnique(list: string[], seen: Set<string>, raw: string, max: number): void {
  if (list.length >= max) return;
  const trimmed = raw.replace(/\s+/g, ' ').trim();
  if (trimmed.length < 2 || trimmed.length > 60) return;
  const key = trimmed.toLowerCase();
  if (!seen.has(key)) { seen.add(key); list.push(trimmed); }
}

const isNoisyToken = (tok: string): boolean =>
  tok.length < 2 || tok.length > 60 || /^https?:\/\//i.test(tok) || /^[0-9]+$/.test(tok) || /^[0-9a-f]{7,}$/i.test(tok) || /^[0-9a-f]{8}-[0-9a-f]{4}-/i.test(tok);

function extractSalientTokens(text: string): string[] {
  if (!text) return [];
  const out: string[] = [];
  const seen = new Set<string>();
  const push = (val: string) => {
    const clean = val.replace(/^['"([{<]+|['")\]}>.,;:!?]+$/g, '').trim();
    if (clean && !isNoisyToken(clean)) addUnique(out, seen, clean, 120);
  };
  let m: RegExpExecArray | null;
  const backtickRe = /`([^`\n]{2,56})`/g;
  while ((m = backtickRe.exec(text)) !== null) {
    const span = m[1].trim();
    if (span.split(/\s+/).length <= 3) push(span);
    if (span.includes('/')) push(span.split('/').pop() ?? '');
  }
  const mentionRe = /(?:^|[\s([{-])(@[A-Za-z0-9][A-Za-z0-9_.-]{1,36})\b/g;
  while ((m = mentionRe.exec(text)) !== null) { push(m[1]); push(m[1].slice(1)); }
  const fileRe = /\b(?:[A-Za-z0-9_.-]+\/){1,6}[A-Za-z0-9_.-]+\.[A-Za-z0-9]{1,8}\b|\b[A-Za-z0-9_-]{2,40}\.(?:ts|tsx|mts|js|mjs|jsx|rs|swift|py|json|toml|md|yml|yaml|sql|sh|css|html)\b/g;
  while ((m = fileRe.exec(text)) !== null) {
    push(m[0]);
    const base = m[0].includes('/') ? m[0].slice(m[0].lastIndexOf('/') + 1) : m[0];
    push(base);
    const dot = base.indexOf('.');
    if (dot >= 3) push(base.slice(0, dot));
  }
  const branchRe = /\b(?:feat|fix|chore|docs|refactor|release|hotfix)\/[A-Za-z0-9._-]{2,40}\b/g;
  while ((m = branchRe.exec(text)) !== null) push(m[0]);
  const identRe = /\b(?:[a-z]+[A-Z][A-Za-z0-9]*|[A-Z][a-z]+[A-Z][A-Za-z0-9]*|[A-Za-z][A-Za-z0-9]*(?:_[A-Za-z0-9]+)+|[a-z][a-z0-9]*(?:-[a-z0-9]+)+)\b/g;
  while ((m = identRe.exec(text)) !== null) if (m[0].length >= 3 && !ALIAS_STOPWORDS.has(m[0].toLowerCase())) push(m[0]);
  return out;
}

export function buildDictationContext(input: DictationContextInput = {}): DictationContextHints {
  const contextualStrings: string[] = [], customPhrases: string[] = [], vocabulary: string[] = [];
  const ctxSeen = new Set<string>(), phraseSeen = new Set<string>(), vocabSeen = new Set<string>();
  const spokenAliases: Record<string, string> = {};
  const collisions = new Set<string>(), agentSpoken: string[] = [];

  const addTerm = (term: string) => {
    addUnique(vocabulary, vocabSeen, term, MAX_VOCABULARY_TERMS);
    addUnique(contextualStrings, ctxSeen, term, MAX_CONTEXTUAL_STRINGS);
  };
  const registerAlias = (key: string, target: string) => {
    const clean = key.replace(/\s+/g, ' ').trim().toLowerCase();
    if (clean.length < 2 || ALIAS_STOPWORDS.has(clean)) return;
    if (spokenAliases[clean] && spokenAliases[clean] !== target) { delete spokenAliases[clean]; collisions.add(clean); }
    else if (!collisions.has(clean)) spokenAliases[clean] = target;
  };

  for (const agent of input.agents ?? []) {
    const id = agent.agent_id?.trim().replace(/^@+/, '');
    if (!id || ALIAS_STOPWORDS.has(id.toLowerCase())) continue;
    const mention = `@${id}`;
    addTerm(id);
    addTerm(mention);
    registerAlias(id, mention);
    const spokenId = normalizeSpokenKey(id);
    if (spokenId) {
      registerAlias(spokenId, mention);
      agentSpoken.push(spokenId);
      const compact = spokenId.replace(/\s+/g, '');
      if (compact.length >= 5 && compact !== spokenId) registerAlias(compact, mention);
    }
    const display = agent.display_name?.trim();
    if (display) {
      addTerm(display);
      const spokenDisp = normalizeSpokenKey(display);
      if (spokenDisp) { registerAlias(spokenDisp, mention); if (spokenDisp !== spokenId) agentSpoken.push(spokenDisp); }
    }
  }

  const slug = input.projectSlug?.trim(), projectName = input.projectName?.trim(), channel = input.channel?.trim().replace(/^#+/, '');
  if (slug) { addTerm(slug); for (const part of slug.split('/')) if (part.trim().length >= 2) addTerm(part.trim()); }
  if (projectName) addTerm(projectName);
  if (channel) addTerm(channel);
  for (const term of input.extraTerms ?? []) if (term) addTerm(term);
  for (const term of CORE_PRIORITY_TERMS) addTerm(term);

  const extracted: string[] = input.draftPrefix ? extractSalientTokens(input.draftPrefix) : [];
  for (let i = (input.recentMessages?.length ?? 0) - 1; i >= 0; i -= 1) {
    const msg = input.recentMessages![i];
    const sender = msg.sender?.trim().replace(/^@+/, '');
    if (sender && !ALIAS_STOPWORDS.has(sender.toLowerCase())) addTerm(sender);
    if (msg.body) extracted.push(...extractSalientTokens(msg.body));
  }
  for (const tok of extracted) addTerm(tok);
  for (const term of CORE_SECONDARY_TERMS) addTerm(term);

  for (const phrase of BASE_CUSTOM_PHRASES) addUnique(customPhrases, phraseSeen, phrase, MAX_CUSTOM_PHRASES);
  for (const spoken of agentSpoken.slice(0, 10)) {
    addUnique(customPhrases, phraseSeen, `ask ${spoken}`, MAX_CUSTOM_PHRASES);
    addUnique(customPhrases, phraseSeen, `tag ${spoken}`, MAX_CUSTOM_PHRASES);
  }
  if (projectName) addUnique(customPhrases, phraseSeen, `in ${projectName}`, MAX_CUSTOM_PHRASES);
  if (channel) addUnique(customPhrases, phraseSeen, `in ${channel}`, MAX_CUSTOM_PHRASES);
  return { contextualStrings, customPhrases, spokenAliases, vocabulary };
}

function preserveCase(source: string, target: string, sentenceStart: boolean, properNoun = false): string {
  if (source.length >= 2 && source === source.toUpperCase() && /[A-Z]/.test(source)) return target.toUpperCase();
  if (!/^[A-Z]/.test(source) || (properNoun && !sentenceStart)) return target;
  return target.charAt(0).toUpperCase() + target.slice(1);
}

function isDistinctiveVocab(term: string): boolean {
  const lower = term.toLowerCase();
  if (AMBIGUOUS_TARGETS.has(lower) || ALIAS_STOPWORDS.has(lower)) return false;
  if (SAFE_ACRONYMS.has(lower) || /[_./@-]/.test(term) || /[a-z][A-Z]/.test(term) || /[A-Z][a-z]+[A-Z]/.test(term)) return true;
  return TECH_CUES.has(lower) && lower.length >= 4 && !GENERIC_TECH.has(lower);
}

function shouldConvertMaine(before: string, after: string): boolean {
  const l = before.slice(-48), r = after.slice(0, 48);
  if (MAINE_NEG_L.test(l) || MAINE_NEG_R.test(r)) return false;
  const lw = wordsOf(l).slice(-5), rw = wordsOf(r).slice(0, 4);
  const p1 = lw[lw.length - 1] ?? '', p2 = lw[lw.length - 2] ?? '';
  return (
    MAINE_RIGHT.has(rw[0] ?? '') || p1 === 'on' || MAINE_LEFT.has(p1) || (p1 === 'in' && MAINE_IN.has(p2)) ||
    (MAINE_PREPS.has(p1) && (MAINE_LEFT.has(p2) || hasAny(lw.slice(0, -1), MAINE_LEFT))) ||
    (p1 === 'the' && hasAny(rw, MAINE_RIGHT))
  );
}

function shouldConvertCash(before: string, after: string): boolean {
  const l = before.slice(-48), r = after.slice(0, 48);
  if (CASH_NEG.test(l) || CASH_NEG.test(r) || /^\s*out\b/i.test(r)) return false;
  const lw = wordsOf(l).slice(-4), rw = wordsOf(r).slice(0, 3);
  if (hasAny(lw, CASH_LEFT) || hasAny(rw, CASH_RIGHT)) return true;
  const p1 = lw[lw.length - 1] ?? '', p2 = lw[lw.length - 2] ?? '';
  return (p1 === 'the' || p1 === 'in' || p2 === 'in') && (hasAny(wordsOf(before.slice(-80)), TECH_CUES) || hasAny(wordsOf(after.slice(0, 80)), TECH_CUES));
}

const shouldConvertSql = (b: string, a: string): boolean =>
  !SQL_NEG.test(b.slice(-56)) && !SQL_NEG.test(a.slice(0, 56)) && hasAny([...wordsOf(b.slice(-56)).slice(-5), ...wordsOf(a.slice(0, 56)).slice(0, 5)], SQL_CUES);

function shouldConvertSync(before: string, after: string, word: string): boolean {
  const l = before.slice(-56), r = after.slice(0, 56);
  if (SYNC_NEG.test(l) || SYNC_NEG.test(r)) return false;
  if (word.toLowerCase() === 'sinked' || /\b(?:in|out\s+of)\s+$/i.test(l)) return true;
  const lw = wordsOf(l).slice(-4), rw = wordsOf(r).slice(0, 3), n1 = rw[0] ?? '';
  if (n1 === 'up' && rw[1] === 'to') return false;
  if (SYNC_RIGHT.has(n1) && (n1 !== 'to' && n1 !== 'from' ? true : hasAny([...lw, ...rw], TECH_CUES))) return true;
  return hasAny(lw, SYNC_LEFT) && (hasAny(lw, TECH_CUES) || hasAny(rw, TECH_CUES));
}

const shouldConvertDag = (b: string, a: string): boolean =>
  !DAG_NEG.test(b.slice(-56)) && !DAG_NEG.test(a.slice(0, 56)) && (hasAny(wordsOf(b.slice(-56)).slice(-4), DAG_LEFT) || hasAny(wordsOf(a.slice(0, 56)).slice(0, 3), DAG_RIGHT));

const shouldPromoteTarget = (lower: string, b: string, a: string): boolean =>
  lower === 'main' ? shouldConvertMaine(b, a)
    : lower === 'cache' ? shouldConvertCash(b, a)
    : lower === 'sql' ? shouldConvertSql(b, a)
    : lower === 'sync' ? shouldConvertSync(b, a, 'sink')
    : lower === 'dag' ? shouldConvertDag(b, a) : false;

function scoreCandidate(cand: string, vocabMap: ReadonlyMap<string, string>, phrases: readonly string[], draftPrefix: string): number {
  let score = 0;
  const full = draftPrefix ? `${draftPrefix} ${cand}` : cand;
  const offset = draftPrefix ? draftPrefix.length + 1 : 0;
  const lowerCand = cand.toLowerCase();
  for (const p of phrases) if (p.length >= 4 && lowerCand.includes(p.toLowerCase())) score += 4;
  const tokenRe = /[A-Za-z0-9@][A-Za-z0-9_./-]*/g;
  let m: RegExpExecArray | null;
  while ((m = tokenRe.exec(cand)) !== null) {
    const tok = m[0];
    const lower = tok.toLowerCase();
    const b = full.slice(0, offset + m.index);
    const a = full.slice(offset + m.index + tok.length);
    if (AMBIGUOUS_TARGETS.has(lower)) { if (shouldPromoteTarget(lower, b, a)) score += 4; continue; }
    if (
      ((lower === 'maine' || lower === 'mane') && shouldConvertMaine(b, a)) ||
      ((lower === 'cash' || lower === 'cashed' || lower === 'cashing') && shouldConvertCash(b, a)) ||
      (lower === 'sequel' && shouldConvertSql(b, a)) ||
      ((lower === 'sink' || lower === 'sinking' || lower === 'sinked') && shouldConvertSync(b, a, tok)) ||
      (lower === 'deck' && shouldConvertDag(b, a))
    ) { score -= 3; continue; }
    const canonical = vocabMap.get(lower);
    if (canonical && isDistinctiveVocab(canonical)) {
      score += /[_./@-]/.test(canonical) || /[a-z][A-Z]/.test(canonical) ? 5 : 3;
      if (tok === canonical) score += 1;
    }
  }
  return score;
}

function selectBestAlternative(primary: string, alts: readonly string[], vocabMap: ReadonlyMap<string, string>, phrases: readonly string[], draftPrefix: string): string {
  const pTrim = primary.trim();
  if (!pTrim || !alts.length) return primary;
  const pWords = wordsOf(pTrim).length;
  let best = primary;
  let bestScore = scoreCandidate(pTrim, vocabMap, phrases, draftPrefix) + 1.5;
  for (const rawAlt of alts) {
    const alt = rawAlt.trim();
    if (!alt || alt === pTrim || Math.abs(wordsOf(alt).length - pWords) > 2 || alt.length < pTrim.length * 0.6 || alt.length > pTrim.length * 1.5) continue;
    const s = scoreCandidate(alt, vocabMap, phrases, draftPrefix);
    if (s > bestScore) { bestScore = s; best = alt; }
  }
  return best === primary ? primary : `${/^\s*/.exec(primary)?.[0] ?? ''}${best}${/\s*$/.exec(primary)?.[0] ?? ''}`;
}

function applySegmentAlternatives(text: string, segments: readonly DictationSegmentAlternative[], vocabMap: ReadonlyMap<string, string>, draftPrefix: string): string {
  let result = text;
  let cursor = 0;
  for (const seg of segments) {
    const sub = seg.substring?.trim();
    if (!sub || !seg.alternatives?.length) continue;
    const idx = result.indexOf(sub, cursor);
    if (idx === -1) continue;
    if (/[A-Za-z0-9_]/.test(result[idx - 1] ?? '') || /[A-Za-z0-9_]/.test(result[idx + sub.length] ?? '')) { cursor = idx + sub.length; continue; }
    const before = (draftPrefix ? `${draftPrefix} ` : '') + result.slice(0, idx);
    const after = result.slice(idx + sub.length);
    const nextWord = wordsOf(after)[0] ?? '';
    const subCan = vocabMap.get(sub.toLowerCase());
    const subDistinct = Boolean(subCan && isDistinctiveVocab(subCan));

    let chosen: string | null = null;
    for (const rawAlt of seg.alternatives) {
      const alt = rawAlt?.trim();
      const altLower = alt?.toLowerCase() ?? '';
      if (!alt || altLower === sub.toLowerCase() || (nextWord && altLower.endsWith(nextWord) && alt.length > nextWord.length + 1)) continue;
      if (AMBIGUOUS_TARGETS.has(altLower)) {
        if (shouldPromoteTarget(altLower, before, after)) {
          chosen = altLower === 'sql' ? 'SQL' : altLower === 'dag' ? 'DAG' : preserveCase(sub, altLower, isSentenceStart(before), sub.toLowerCase() === 'maine');
          break;
        }
        continue;
      }
      const altCan = vocabMap.get(altLower);
      if (altCan && isDistinctiveVocab(altCan) && !subDistinct) { chosen = altCan; break; }
    }
    if (chosen) result = result.slice(0, idx) + chosen + result.slice(idx + sub.length);
    cursor = idx + (chosen ? chosen.length : sub.length);
  }
  return result;
}

function replaceAfterOffset(full: string, offset: number, re: RegExp, fn: (m: RegExpExecArray, b: string, a: string) => string | null): string {
  let out = '';
  let lastIdx = 0;
  let m: RegExpExecArray | null;
  re.lastIndex = offset;
  while ((m = re.exec(full)) !== null) {
    const end = m.index + m[0].length;
    const rep = fn(m, full.slice(0, m.index), full.slice(end));
    if (rep !== null && rep !== m[0]) { out += full.slice(lastIdx, m.index) + rep; lastIdx = end; }
    if (m[0].length === 0) re.lastIndex += 1;
  }
  return lastIdx === 0 ? full : out + full.slice(lastIdx);
}

const COMPOUND_RULES: readonly [RegExp, (m: RegExpExecArray, b: string, a: string) => string | null][] = [
  [/\bsequel[\s-]+(?:lite|light)\b/gi, (m) => (m[0] === m[0].toUpperCase() ? 'SQLITE' : 'SQLite')],
  [/\ba\s+sink\b/gi, (m, b, a) => (hasAny(nearbyWords(b, a), ASYNC_CUES) ? preserveCase(m[0], 'async', isSentenceStart(b)) : null)],
  [/\bre[\s-]+bas(e|ed|ing|es)\b/gi, (m, b) => preserveCase(m[0], `rebas${m[1].toLowerCase()}`, isSentenceStart(b))],
  [/\bwork[\s-]+tree(s)?\b/gi, (m, b) => preserveCase(m[0], `worktree${(m[1] ?? '').toLowerCase()}`, isSentenceStart(b))],
  [/\bauto\s+merg(e|ed|ing|es)\b/gi, (m, b) => preserveCase(m[0], `auto-merg${m[1].toLowerCase()}`, isSentenceStart(b))],
  [/\bcherry\s+pick(s|ed|ing)?\b/gi, (m, b) => preserveCase(m[0], `cherry-pick${(m[1] ?? '').toLowerCase()}`, isSentenceStart(b))],
  [/\b(?:pie|pi|py)\s+test\b/gi, (m) => (m[0] === m[0].toUpperCase() ? 'PYTEST' : 'pytest')],
  [/\btype\s*script\b/gi, (m) => (m[0] === m[0].toUpperCase() ? 'TYPESCRIPT' : 'TypeScript')],
  [/\bswift\s*u\s*i\b/gi, (m) => (m[0] === m[0].toUpperCase() ? 'SWIFTUI' : 'SwiftUI')],
  [/\b(?:pool|pole)\s+request(s)?\b/gi, (m, b) => preserveCase(m[0], `pull request${(m[1] ?? '').toLowerCase()}`, isSentenceStart(b))],
  [/\blocal\s+host\b/gi, (m) => (m[0] === m[0].toUpperCase() ? 'LOCALHOST' : 'localhost')],
  [/\bclip\s+[ep]\b|\bClippy\b/g, (m, b, a) => (hasAny(nearbyWords(b, a), TECH_CUES) && !(m[0] === 'Clippy' && isSentenceStart(b)) ? 'clippy' : null)],
  [/\bplay\s+right\b/gi, (m, b, a) => (hasAny(nearbyWords(b, a), TECH_CUES) ? (m[0] === m[0].toUpperCase() ? 'PLAYWRIGHT' : 'Playwright') : null)],
  [/\bp\.?\s*r\.?\b/gi, (m, b, a) => (m[0] !== 'PR' && (/^\s*#\d+/.test(a) || hasAny(nearbyWords(b, a, 3), TECH_CUES)) ? 'PR' : null)],
];

function applyContextualHomophones(text: string, draftPrefix: string): string {
  const prefix = draftPrefix.trimEnd().slice(-80);
  const offset = prefix ? prefix.length + 1 : 0;
  let full = prefix ? `${prefix} ${text}` : text;
  for (const [re, fn] of COMPOUND_RULES) full = replaceAfterOffset(full, offset, re, fn);
  full = replaceAfterOffset(full, offset, /\b(?:Maine|mane)\b/gi, (m, b, a) =>
    shouldConvertMaine(b, a) ? preserveCase(m[0], 'main', isSentenceStart(b), m[0].toLowerCase() === 'maine') : null);
  full = replaceAfterOffset(full, offset, /\bcash(es|ed|ing)?\b/gi, (m, b, a) => {
    if (!shouldConvertCash(b, a)) return null;
    const s = (m[1] ?? '').toLowerCase();
    return preserveCase(m[0], s === 'es' ? 'caches' : s === 'ed' ? 'cached' : s === 'ing' ? 'caching' : 'cache', isSentenceStart(b));
  });
  full = replaceAfterOffset(full, offset, /\bsequel\b/gi, (_m, b, a) => (shouldConvertSql(b, a) ? 'SQL' : null));
  full = replaceAfterOffset(full, offset, /\bsink(s|ed|ing)?\b/gi, (m, b, a) => {
    if (!shouldConvertSync(b, a, m[0])) return null;
    const s = (m[1] ?? '').toLowerCase();
    return preserveCase(m[0], s === 's' ? 'syncs' : s === 'ed' ? 'synced' : s === 'ing' ? 'syncing' : 'sync', isSentenceStart(b));
  });
  full = replaceAfterOffset(full, offset, /\bdeck\b/gi, (_m, b, a) => (shouldConvertDag(b, a) ? 'DAG' : null));
  return full.slice(offset);
}

function applySpokenAgentMentions(text: string, spokenAliases: Readonly<Record<string, string>>, draftPrefix: string): string {
  const entries = Object.entries(spokenAliases).filter(([k, v]) => k.trim().length >= 2 && v.startsWith('@')).sort((a, b) => b[0].length - a[0].length);
  if (!entries.length) return text;
  const aliasPattern = entries.map(([k]) => escapeRegExp(k).replace(/\s+/g, '[\\s-]+')).join('|');
  const lookup = new Map<string, string>();
  for (const [k, v] of entries) { lookup.set(k.toLowerCase(), v); const n = normalizeSpokenKey(k); if (n) lookup.set(n, v); }
  const resolve = (s: string): string | undefined => lookup.get(s.toLowerCase()) ?? lookup.get(normalizeSpokenKey(s));

  const atRe = new RegExp(`(^|[\\s([{\\u2014-])at\\s+(${aliasPattern})(?=$|[^A-Za-z0-9_-])`, 'gi');
  const afterAt = text.replace(atRe, (full, lead: string, matched: string) => { const t = resolve(matched); return t ? `${lead}${t}` : full; });

  const prefix = draftPrefix.trimEnd().slice(-24);
  const offset = prefix ? prefix.length + 1 : 0;
  const full = prefix ? `${prefix} ${afterAt}` : afterAt;
  const verbRe = new RegExp(`\\b(ask|tag|mention)(\\s+)(${aliasPattern})(?=$|[^A-Za-z0-9_-])`, 'gi');
  return replaceAfterOffset(full, 0, verbRe, (m) => {
    if (m.index + m[1].length + m[2].length < offset) return null;
    const t = resolve(m[3]);
    return t ? `${m[1]}${m[2]}${t}` : null;
  }).slice(offset);
}

function applyCanonicalSymbolCasing(text: string, vocabMap: ReadonlyMap<string, string>): string {
  return text.replace(/\b[A-Za-z][A-Za-z0-9_.-]{1,50}\b/g, (tok) => {
    if (tok === tok.toUpperCase() && tok.length >= 4) return tok;
    const can = vocabMap.get(tok.toLowerCase());
    if (!can || can === tok) return tok;
    return SAFE_ACRONYMS.has(tok.toLowerCase()) || /[a-z][A-Z]/.test(can) || /[A-Z][a-z]+[A-Z]/.test(can) || /\.[a-z0-9]{1,6}$/i.test(can) ? can : tok;
  });
}

export function disambiguateTranscript(text: string, options: DisambiguateTranscriptOptions = {}): string {
  if (!text || !text.trim()) return text;
  const context = options.context ?? null;
  const draftPrefix = options.draftPrefix ?? '';
  const vocabMap = new Map<string, string>();
  if (context) {
    for (const term of [...context.vocabulary, ...context.contextualStrings]) {
      const key = term.toLowerCase();
      if (!vocabMap.has(key)) vocabMap.set(key, term);
    }
  }
  let out = text;
  if (options.alternatives?.length) out = selectBestAlternative(out, options.alternatives, vocabMap, context?.customPhrases ?? [], draftPrefix);
  if (options.segments?.length) out = applySegmentAlternatives(out, options.segments, vocabMap, draftPrefix);
  out = applyContextualHomophones(out, draftPrefix);
  if (context && Object.keys(context.spokenAliases).length > 0) out = applySpokenAgentMentions(out, context.spokenAliases, draftPrefix);
  if (vocabMap.size > 0) out = applyCanonicalSymbolCasing(out, vocabMap);
  return out;
}
