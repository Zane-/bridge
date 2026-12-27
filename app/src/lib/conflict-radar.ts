import type { DispatchRun, RunEvent } from '@/types/bridge';

export type FileTouchMode = 'write' | 'read';

export type FileOverlapSeverity = 'write_conflict' | 'read_write_overlap';

export interface RunFileTouch {
  runId: string;
  agentId: string;
  scopeKey: string;
  mode: FileTouchMode;
  tool: string;
  lastTs: string;
}

export interface FileOverlapAlert {
  path: string;
  severity: FileOverlapSeverity;
  touches: RunFileTouch[];
}

const WRITE_TOOL_RE =
  /(?:edit|write|patch|replace|create_file|delete_file|remove_file|notebook_edit|multi_edit)/i;

function classifyToolMode(tool: string): FileTouchMode {
  return WRITE_TOOL_RE.test(tool) ? 'write' : 'read';
}

function normalizePath(raw: string): string {
  return raw.trim().replace(/^\.\//, '');
}

/**
 * Scans currently active agent runs and their streamed `tool_call.files` to detect live
 * cross-run file overlap (write/write conflicts and read/write overlaps). Pure read/read
 * overlap is omitted to keep the radar high-signal.
 */
export function detectRunFileOverlaps(
  activeRuns: DispatchRun[],
  runEventsByRunId: Record<string, RunEvent[]>,
): FileOverlapAlert[] {
  if (activeRuns.length < 2) return [];

  // Map normalized file path -> Map<runId, RunFileTouch>
  const byFile = new Map<string, Map<string, RunFileTouch>>();

  for (const run of activeRuns) {
    const events = runEventsByRunId[run.id];
    if (!events || events.length === 0) continue;
    for (const ev of events) {
      if (ev.kind !== 'tool_call') continue;
      const files = ev.data.files;
      if (!files || files.length === 0) continue;
      const mode = classifyToolMode(ev.data.tool);
      for (const rawPath of files) {
        const path = normalizePath(rawPath);
        if (!path) continue;
        let runMap = byFile.get(path);
        if (!runMap) {
          runMap = new Map<string, RunFileTouch>();
          byFile.set(path, runMap);
        }
        const existing = runMap.get(run.id);
        if (!existing) {
          runMap.set(run.id, {
            runId: run.id,
            agentId: run.agent_id,
            scopeKey: run.scope_key,
            mode,
            tool: ev.data.tool,
            lastTs: ev.ts,
          });
        } else {
          // Promote read -> write if this run also edited the file.
          const nextMode: FileTouchMode =
            existing.mode === 'write' || mode === 'write' ? 'write' : 'read';
          runMap.set(run.id, {
            ...existing,
            mode: nextMode,
            tool: nextMode === mode ? ev.data.tool : existing.tool,
            lastTs: ev.ts > existing.lastTs ? ev.ts : existing.lastTs,
          });
        }
      }
    }
  }

  const alerts: FileOverlapAlert[] = [];
  for (const [path, runMap] of byFile.entries()) {
    if (runMap.size < 2) continue;
    const touches = Array.from(runMap.values()).sort((a, b) => {
      if (a.mode !== b.mode) return a.mode === 'write' ? -1 : 1;
      return b.lastTs.localeCompare(a.lastTs);
    });
    const writeCount = touches.filter((t) => t.mode === 'write').length;
    if (writeCount === 0) continue;
    alerts.push({
      path,
      severity: writeCount >= 2 ? 'write_conflict' : 'read_write_overlap',
      touches,
    });
  }

  return alerts.sort((a, b) => {
    if (a.severity !== b.severity) {
      return a.severity === 'write_conflict' ? -1 : 1;
    }
    return a.path.localeCompare(b.path);
  });
}
