# Task file sync

A project can keep its tasks as files in its repository. The hub runs a command there that prints
them as JSON and applies the result to the project's work items and milestones. It goes one way,
files to Bridge.

## Setting it up

In the app, open the project in Settings and find **Task File Sync**. Only the hub admin sees it.
Enter the export command, for example:

```text
/opt/homebrew/bin/python3 scripts/bridge_tasks.py --ref HEAD
```

Or over REST, where `env` can also be set (`null` turns the sync off):

```http
PATCH /api/dispatch/projects/{slug}
{ "task_sync": { "command": ["python3", "scripts/bridge_tasks.py", "--ref", "HEAD"],
                 "timeout_secs": 300, "env": {} } }
```

The command cannot be set or read over MCP. The hub needs a local checkout of the project
(`cwd` in `dispatch.toml`, or an absolute path in the project's codepaths).

## When it runs

- Every minute the hub checks the tip of the default branch (fetching `origin` when there is one)
  and syncs when it has moved.
- **Sync now** syncs the current tip even if it has not moved, which repairs items that drifted.
- A failed export is not retried until the branch or the command changes, or you press Sync now.

## How the command runs

The command runs in a throwaway detached worktree of the commit, without a shell, with only `PATH`,
`HOME`, `USER`, `LOGNAME`, `LANG`, `TMPDIR`, `CARGO_HOME`, `RUSTUP_HOME` and your `env`, under a
timeout (default 300 seconds). The `PATH` is the hub's, so use an absolute path if it finds the
wrong interpreter.

This is not a sandbox. The command is fixed by you, but the script it runs comes from the default
branch and runs as the hub user, so whatever gets merged there runs on the hub machine.

## The export

stdout must be one JSON document in the `bridge-tasks/1` format, at most 16 MiB:

```json
{
  "format": "bridge-tasks/1",
  "commit": "<full 40-character SHA that was read>",
  "milestones": [{ "external_id": "M1", "title": "M1 — First run", "sort_order": 1 }],
  "items": [{
    "external_id": "P4.3", "title": "P4.3 — Some title", "kind": "task",
    "status": "blocked", "priority": "P1", "milestone": "M1", "blocked_by": ["P4.2"],
    "prs": [41], "path": "docs/tasks/p4/P4.3.md", "type": "feature", "subsystem": null,
    "tags": [], "create": true
  }]
}
```

`kind` is `task`, `bug` or `design`. `status` is `backlog`, `ready`, `in_progress`, `blocked` or
`closed`. `blocked_by` lists the blockers that are still open. Errors go on stderr with a non-zero
exit status.

The export is refused, and nothing changes, when it is not for the commit that was checked out,
when that commit does not descend from the last synced one, or when anything in it is invalid. If
the branch's history was rewritten, use **Reset last synced commit**.

## Who owns what

- The files own title, kind, status, priority, milestone and blockers.
- Bridge keeps claims, messages, reviews, pull request links and descriptions.
- Items are matched on `external_id`; a missing one is created only when `create` is true.
- Nothing is deleted. Items that are no longer in the files are listed as missing.
- While an item's pull request is open, `in_review`, `changes_requested` and `approved` survive
  everything but `closed`. A live claim keeps `in_progress` over `backlog` or `ready`.
- A merged pull request does not finish a synced item. The task file does.
- Synced items are read-only in Bridge. The Work Queue offers ready ones while the project has a
  sync command.
