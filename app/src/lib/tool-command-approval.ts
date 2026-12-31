import type { ApprovalOption, ApprovalRequest, DecideApprovalInput } from '../types/bridge';

export const MAX_ALLOWED_COMMAND_CHARS = 128;
export const MAX_ALLOWED_COMMAND_TOKENS = 4;

const SHELL_METACHAR_RE = /[|&;$`<>(){}\n\r\0'"\\*?~!]/;

const ALLOWED_XCRUN_SUBCOMMANDS = new Set([
  'simctl',
  'swift',
  'swiftc',
  'xcodebuild',
  'xctrace',
  'instruments',
]);

const HARD_DENIED_BINARIES = new Set([
  'bash',
  'sh',
  'zsh',
  'fish',
  'csh',
  'tcsh',
  'dash',
  'ksh',
  'env',
  'sudo',
  'su',
  'doas',
  'eval',
  'exec',
  'xargs',
  'nohup',
  'screen',
  'tmux',
  'osascript',
  'open',
  'launchctl',
  'at',
  'cron',
  'crontab',
  'rm',
  'rmdir',
  'dd',
  'mkfs',
  'diskutil',
  'chmod',
  'chown',
  'kill',
  'pkill',
  'killall',
  'cat',
  'less',
  'more',
  'curl',
  'wget',
  'nc',
  'ncat',
  'netcat',
  'socat',
  'ssh',
  'scp',
  'sftp',
  'rsync',
  'ftp',
  'telnet',
  'security',
  'defaults',
  'pbcopy',
  'pbpaste',
  'printenv',
  'set',
  'export',
  'base64',
  'xxd',
  'hexdump',
  'od',
  'strings',
  'sqlite3',
  'psql',
  'mysql',
  'redis-cli',
  'docker',
  'podman',
  'kubectl',
  'helm',
  'terraform',
  'aws',
  'gcloud',
  'az',
  'git',
  'gh',
  'rtk',
]);

const SCRIPT_EXTENSIONS = new Set([
  'py',
  'js',
  'mjs',
  'cjs',
  'ts',
  'mts',
  'cts',
  'rb',
  'pl',
  'sh',
  'swift',
  'go',
]);

const RUNNER_SUBCOMMANDS = new Set(['run', 'exec', 'x']);
const SCRIPT_INTERPRETERS = new Set([
  'python',
  'python3',
  'node',
  'deno',
  'bun',
  'tsx',
  'ruby',
  'perl',
]);

const TOOLCHAIN_COMMANDS_PREVIEW: Record<string, string> = {
  rust: 'cargo · rustfmt · rustc',
  'node / ts': 'node · npm · npx · pnpm · yarn · tsc',
  python: 'python3 · pytest · uv',
  'swift / ios': 'swift · swiftc · xcodebuild · xcrun simctl · xcodegen · plutil · pod',
  go: 'go · gofmt',
};

function isValidPathSegment(seg: string): boolean {
  return seg.length > 0 && !seg.startsWith('.') && /^[A-Za-z0-9._-]+$/.test(seg);
}

function isValidCommandProgram(token: string): boolean {
  if (!token || token.startsWith('-') || token.startsWith('/')) return false;
  if (token.includes('/')) {
    const normalized = token.startsWith('./') ? token.slice(2) : token;
    if (!normalized.startsWith('scripts/')) return false;
    const rest = normalized.slice('scripts/'.length);
    return rest.length > 0 && rest.split('/').every(isValidPathSegment);
  }
  return /^[A-Za-z0-9][A-Za-z0-9._+-]*$/.test(token);
}

function isValidSubcommandToken(token: string): boolean {
  return (
    token.length > 0 &&
    !token.startsWith('-') &&
    !token.startsWith('.') &&
    !token.includes('/') &&
    /^[A-Za-z0-9._:-]+$/.test(token)
  );
}

function isValidRelativePathToken(token: string): boolean {
  if (!token.includes('/') || token.startsWith('/') || token.startsWith('-')) return false;
  const normalized = token.startsWith('./') ? token.slice(2) : token;
  if (!normalized || normalized.startsWith('/') || normalized.endsWith('/')) return false;
  return normalized.split('/').every(isValidPathSegment);
}

function looksLikeScriptFile(token: string): boolean {
  const dot = token.lastIndexOf('.');
  if (dot <= 0 || dot === token.length - 1) return false;
  return SCRIPT_EXTENSIONS.has(token.slice(dot + 1).toLowerCase());
}

/**
 * Validates a command prefix for `tool_command` cards, mirroring `bridge_core::validate_allowed_command`.
 * Returns `null` when valid, or a user-facing error message when invalid.
 */
export function validateToolCommandPrefix(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) {
    return 'Enter a command prefix to allow.';
  }
  if (trimmed.length > MAX_ALLOWED_COMMAND_CHARS) {
    return `Command prefix must be at most ${MAX_ALLOWED_COMMAND_CHARS} characters.`;
  }
  if (SHELL_METACHAR_RE.test(trimmed)) {
    return 'Use a plain command prefix without shell pipes, chains, redirects, or quotes.';
  }
  const tokens = trimmed.split(/\s+/);
  if (tokens[0]?.toLowerCase() === 'rtk') {
    tokens.shift();
  }
  if (tokens.length === 0 || tokens.length > MAX_ALLOWED_COMMAND_TOKENS) {
    return `Enter 1 to ${MAX_ALLOWED_COMMAND_TOKENS} tokens (e.g. python3 scripts/check.py).`;
  }
  const program = tokens[0];
  if (!isValidCommandProgram(program)) {
    return `"${program}" is not a valid command name or scripts/<file> path.`;
  }
  const baseLower = (program.split('/').pop() ?? program).toLowerCase();
  if (HARD_DENIED_BINARIES.has(baseLower)) {
    return `"${program}" is permanently blocked by sandbox policy.`;
  }
  if (baseLower === 'xcrun') {
    const sub = tokens[1];
    if (!sub) {
      return 'Blanket "xcrun" is blocked; specify a safe subcommand like "xcrun simctl".';
    }
    if (!ALLOWED_XCRUN_SUBCOMMANDS.has(sub.toLowerCase())) {
      return `"xcrun ${sub}" is not in the safe xcrun subcommand allow-list.`;
    }
  }
  const argStart = baseLower === 'xcrun' ? 2 : 1;
  for (let i = argStart; i < tokens.length; i += 1) {
    const tok = tokens[i];
    if (tok === '-m') {
      const mod = tokens[i + 1];
      if (!mod || !isValidSubcommandToken(mod)) {
        return 'Flag "-m" must be followed by a valid module name.';
      }
      i += 1;
      continue;
    }
    if (!isValidSubcommandToken(tok) && !isValidRelativePathToken(tok)) {
      return `"${tok}" is not a valid subcommand or repo-relative script path.`;
    }
  }
  return null;
}

/**
 * Extracts the raw CLI command from a tool-command approval card's markdown details, e.g.:
 * `@opus-mac tried to run:\n\`python3 scripts/check-filenames.py\``
 */
export function extractAttemptedCommandFromDetails(details: string): string | null {
  const match = details.match(/tried to run:\s*\n?\s*`([^`\n]+)`/i);
  const cmd = match?.[1]?.trim();
  return cmd ? cmd : null;
}

/**
 * Derives ordered, deduplicated safe command prefixes (narrowest first) from the card's
 * target and attempted command details. Works for both newly-generated granular cards and
 * older cards whose `target` was only the base binary (e.g. `python3`).
 */
export function extractGranularCommandCandidates(target: string, details: string): string[] {
  const candidates: string[] = [];
  const seen = new Set<string>();

  const pushIfValid = (raw: string) => {
    const normalized = raw.trim().replace(/\s+/g, ' ');
    if (!normalized) return;
    if (validateToolCommandPrefix(normalized) !== null) return;
    const key = normalized.toLowerCase();
    if (seen.has(key)) return;
    seen.add(key);
    candidates.push(normalized);
  };

  const attempted = extractAttemptedCommandFromDetails(details);
  if (attempted && !SHELL_METACHAR_RE.test(attempted)) {
    const tokens = attempted.trim().split(/\s+/);
    if (tokens[0]?.toLowerCase() === 'rtk') {
      tokens.shift();
    }
    const first = tokens[0];
    if (first) {
      const isXcrun = first.toLowerCase() === 'xcrun';
      const base = isXcrun ? (tokens[1] ? `xcrun ${tokens[1].toLowerCase()}` : '') : first;
      const nextIdx = isXcrun ? 2 : 1;

      if (base && validateToolCommandPrefix(base) === null) {
        if (!first.includes('/') && !looksLikeScriptFile(first)) {
          const next = tokens[nextIdx];
          if (next === '-m' && tokens[nextIdx + 1] && isValidSubcommandToken(tokens[nextIdx + 1])) {
            pushIfValid(`${base} -m ${tokens[nextIdx + 1]}`);
          } else if (next && (isValidRelativePathToken(next) || looksLikeScriptFile(next))) {
            pushIfValid(`${base} ${next}`);
          } else if (next && isValidSubcommandToken(next)) {
            if (RUNNER_SUBCOMMANDS.has(next.toLowerCase())) {
              const targetTok = tokens[nextIdx + 1];
              if (targetTok && (isValidRelativePathToken(targetTok) || looksLikeScriptFile(targetTok))) {
                pushIfValid(`${base} ${next} ${targetTok}`);
              } else if (targetTok && isValidSubcommandToken(targetTok)) {
                const scriptTok = tokens[nextIdx + 2];
                if (
                  SCRIPT_INTERPRETERS.has(targetTok.toLowerCase()) &&
                  scriptTok &&
                  (isValidRelativePathToken(scriptTok) || looksLikeScriptFile(scriptTok))
                ) {
                  pushIfValid(`${base} ${next} ${targetTok} ${scriptTok}`);
                }
                pushIfValid(`${base} ${next} ${targetTok}`);
              }
            }
            pushIfValid(`${base} ${next}`);
          }
        }
        // Push the target before the broad base binary if target itself is more specific.
        pushIfValid(target);
        pushIfValid(base);
      }
    }
  }

  pushIfValid(target);
  return candidates;
}

export interface DetectedToolchainOption {
  label: string;
  toolchainName: string;
  commandsPreview?: string;
}

/** Finds an "Allow always (<Toolchain>)" preset option on the card, if present. */
export function detectToolchainOption(
  optionSpecs: readonly ApprovalOption[],
): DetectedToolchainOption | null {
  for (const spec of optionSpecs) {
    if (!spec.approves) continue;
    const match = spec.label.trim().match(/^Allow always \((.+)\)$/i);
    if (match?.[1]) {
      const toolchainName = match[1].trim();
      return {
        label: spec.label,
        toolchainName,
        commandsPreview: TOOLCHAIN_COMMANDS_PREVIEW[toolchainName.toLowerCase()],
      };
    }
  }
  return null;
}

export interface BuildToolCommandDecisionParams {
  action: 'always' | 'once' | 'deny';
  scopeMode: 'command' | 'toolchain';
  commandPrefix: string;
  approval: Pick<ApprovalRequest, 'target'>;
  optionSpecs: readonly ApprovalOption[];
  note?: string;
}

/**
 * Builds the `DecideApprovalInput` payload for a `tool_command` approval card.
 *
 * Uses existing pre-built option labels directly when they already match the selected scope,
 * and attaches `allowed_command` whenever the operator narrows or customizes the command prefix.
 */
export function buildToolCommandDecisionPayload({
  action,
  scopeMode,
  commandPrefix,
  approval,
  optionSpecs,
  note,
}: BuildToolCommandDecisionParams): DecideApprovalInput {
  const cleanNote = note?.trim() || undefined;
  const trimmedCmd = commandPrefix.trim().replace(/\s+/g, ' ');
  const normalizedTarget = approval.target.trim().replace(/\s+/g, ' ');

  if (action === 'deny') {
    const denySpec =
      optionSpecs.find((spec) => !spec.approves) ??
      optionSpecs.find((spec) => spec.label.toLowerCase() === 'deny');
    return {
      decision: denySpec?.label ?? 'Deny',
      note: cleanNote,
    };
  }

  if (action === 'always') {
    if (scopeMode === 'toolchain') {
      const tc = detectToolchainOption(optionSpecs);
      if (tc) {
        return {
          decision: tc.label,
          note: cleanNote,
        };
      }
    }

    // Prefer an exact matching "Allow always: <cmd>" option on the card when present.
    const exactGranular = optionSpecs.find(
      (spec) =>
        spec.approves &&
        spec.label.trim().toLowerCase() === `allow always: ${trimmedCmd.toLowerCase()}`,
    );
    if (exactGranular) {
      return {
        decision: exactGranular.label,
        note: cleanNote,
      };
    }

    // Plain "Allow always" already targets `approval.target` without an override.
    const plainAlways = optionSpecs.find(
      (spec) => spec.approves && spec.label.trim().toLowerCase() === 'allow always',
    );
    if (plainAlways && trimmedCmd.toLowerCase() === normalizedTarget.toLowerCase()) {
      return {
        decision: plainAlways.label,
        note: cleanNote,
      };
    }

    // Otherwise pass `allowed_command` so the server validates and records the exact granular rule
    // (works for both new cards and legacy cards that only offered "Allow always (<Toolchain>)").
    const anyAlways = optionSpecs.find(
      (spec) => spec.approves && spec.label.trim().toLowerCase().startsWith('allow always'),
    );
    return {
      decision: anyAlways?.label ?? 'Allow always',
      allowed_command: trimmedCmd,
      note: cleanNote,
    };
  }

  // action === 'once'
  const allowOnce = optionSpecs.find(
    (spec) => spec.approves && spec.label.trim().toLowerCase() === 'allow once',
  );
  const onceLabel = allowOnce?.label ?? 'Allow once';
  if (trimmedCmd && trimmedCmd.toLowerCase() !== normalizedTarget.toLowerCase()) {
    return {
      decision: onceLabel,
      allowed_command: trimmedCmd,
      note: cleanNote,
    };
  }
  return {
    decision: onceLabel,
    note: cleanNote,
  };
}
