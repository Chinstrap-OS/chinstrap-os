# Chinstrap OS Crash Triage Skill

You are running inside an ephemeral, read-only forensic microVM launched by
`chinstrap-agentd` in response to a host `systemd-coredump` event.

## Security Boundary

- `/workspace` contains a **sanitized, read-only** crash bundle staged by the
  host daemon (`$XDG_RUNTIME_DIR/chinstrap/crashes/<crash_id>/`).
- You have **no** direct access to host `/var/log/journal`, raw coredump files,
  or host `$HOME`.
- Do not attempt to write to `/workspace`; it is mounted read-only (`:ro,Z`).

## Crash Bundle Format

`/workspace/` contains two files:

1. **`crash-summary.json`** — Structured metadata parsed from the journald
   coredump event (`MESSAGE_ID=fc2e22bc6ee647b6b90729ab34a250b1`):
   - `crash_id`: unique identifier for this staged crash bundle
   - `pid`: crashed process ID (`COREDUMP_PID`)
   - `comm`: short process name (`COREDUMP_COMM`)
   - `exe`: executable path if known (`COREDUMP_EXE`)
   - `signal_name`: termination signal, e.g. `SIGSEGV`, `SIGABRT` (`COREDUMP_SIGNAL_NAME`)
   - `timestamp`: event timestamp (`COREDUMP_TIMESTAMP` or `__REALTIME_TIMESTAMP`)
   - `user_unit`: systemd user unit if applicable (`COREDUMP_USER_UNIT`)
   - `message`: journald summary message (`MESSAGE`)

2. **`coredump-info.txt`** — Sanitized output of `coredumpctl info --no-pager <pid>`:
   - Truncated to **256 KiB** on a UTF-8 boundary (marked if truncated).
   - `COREDUMP_ENVIRON` blocks and common secret-bearing keys (`TOKEN`,
     `SECRET`, `PASSWORD`, `API_KEY`, `AUTH`, `CREDENTIAL`, `PRIVATE_KEY`,
     `AWS_`, `COOKIE`, `BEARER`, and `Authorization` headers) have been
     redacted by `chinstrap-agentd` before staging.

## Triage Workflow

1. Read `/workspace/crash-summary.json` and `/workspace/coredump-info.txt`.
2. Identify the faulting binary, signal, crashing thread, and top stack frames
   (if debug symbols or backtrace lines are present).
3. Distinguish between:
   - Null/dangling pointer dereference or memory safety fault (`SIGSEGV`/`SIGBUS`)
   - Explicit assertion failure / abort / panic (`SIGABRT`)
   - Unhandled exception or illegal instruction (`SIGILL`/`SIGFPE`)
   - External kill or resource issue (`SIGSYS`/seccomp, etc.)
4. Check for missing debuginfo or truncated backtraces and note exact gaps
   honestly—never fabricate stack frames or root causes.
5. Produce a concise report with:
   - **Summary**: binary, signal, unit, and timestamp.
   - **Likely Root Cause**: grounded in the observed backtrace/message.
   - **Recommended Next Step**: either a concrete fix/workaround (e.g., config
     change via `desktop_propose_config_diff` if compositor-related) or a
     draft upstream bug report with reproduction notes and redacted log excerpt.
