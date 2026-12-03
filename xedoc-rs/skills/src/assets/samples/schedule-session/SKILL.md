---
name: schedule-session
description: Create a recurring Xedoc session task with the native scheduler on macOS, Windows, or Linux.
---

# Schedule Session

Use the installer in `scripts/create_job.py`. It supports macOS LaunchAgents,
Windows Task Scheduler, and Linux systemd user timers. Do not hand-write
scheduler jobs or substitute cron. If the required native scheduler is
unavailable, stop and explain the blocker.

## Gather the request

Ask for the schedule, exact task, session mode, and unattended authorization
together when structured input is available:

- Schedule: `daily-0`, `daily-9`, `twice-daily`, `every-6h`, `every-2h`,
  `hourly`, or `custom`. Custom uses a JSON array with `Hour`, `Minute`, and
  optional `Weekday` (Monday=0 through Sunday=6), for example
  `[{"Hour":0,"Minute":0}]`.
- Exact task text to submit each time.
- Session: `resume` continues this conversation; `fresh` starts a new session
  each time in the current working directory.
- Confirm that consequential actions in the recurring task are authorized to
  run unattended. Creating the schedule does not itself grant that authority.

For `resume`, the installer reads the current session ID only from
`XEDOC_THREAD_ID` in the invoking agent's environment and fails if it is
missing or invalid. Never infer the ID from another job, a copied example, or
the latest session in the directory. Do not store secrets in the task text.

## Install

For a daily job, use `--catch-up daily` unless the user wants missed runs
skipped. Catch-up supports one daily time, optionally filtered by weekday.
Do not use it for multiple times per day or hourly schedules. If the user
chooses skip, pass `--catch-up skip`.

Before installing a daily catch-up job, tell the user it may submit today's
task immediately if today's scheduled time has passed. Do not manually trigger
the new job unless requested.

Invoke the installer with the confirmed values. For example:

```sh
python3 scripts/create_job.py \
  --schedule daily-9 \
  --name morning-check \
  --task 'Check the project status.' \
  --mode resume \
  --cwd "$PWD" \
  --catch-up daily
```

For custom times, include `--schedule custom --calendar-json '<JSON array>'`.
For `fresh`, omit `--session-id`; for `resume`, let the installer read
`XEDOC_THREAD_ID`.

The installer creates a uniquely named per-user job and does not update or
remove existing jobs. It saves the runner and a private job configuration
under `$XEDOC_HOME/scheduled-sessions/`, then registers the job with the
platform's native scheduler. The runner starts the local app-server daemon
before submitting work through the controller API.

Each run uses the installing user's session and XEDOC_HOME. It does not add
approvals, enable Matrix, or bypass authentication and permission checks.
Scheduled work may wait or fail if the user is logged out, credentials are
expired, or an interactive permission is required. In `resume` mode, an idle
session receives a new turn and an active session is steered. In `fresh` mode,
a new session and turn are started.

If installation fails, report the concrete error and do not try a different
scheduler or modify an existing job as a workaround.

## Existing scheduled jobs

Never modify, reload, or remove an existing scheduled job unless the user
explicitly requests that exact operation. Do not infer task submission or
completion from logs or a briefing file alone.

## Report

Report the returned label, local schedule, catch-up policy, session mode, task
summary, scheduler registration path, and job/runner paths.
