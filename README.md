# amnesia

**Did Claude Code really forget? Check your own sessions.**

When a session gets long, Claude Code replaces the conversation with a summary. `amnesia` reads the
logs already on your disk and shows what the summary kept, what it lost, and how many files Claude
opened again afterwards. It runs offline and never changes your logs.

```
 amnesia   shop-api  Add refunds to the orders API
  #1 214k→12k   #2 188k→9k
  3 missing  2 unclear  8 kept   auto 2026-01-15 09:18 UTC

┌ Forgotten ────────────────────────────────┐┌ Compare ──────────────────────────────────┐
│ ✗ rule     The refund flag must stay disa ││ BEFORE                                    │
│ ✗ file     /home/dev/shop-api/config/feat ││ Never edit files under db/migrations, the │
│ ✗ failure  Run idempotency tests → Integr ││ DBA team owns them.                       │
│ ~ rule     Never edit files under db/migr ││                                           │
│ ~ rule     Don't use floats for money any ││ CLOSEST IN THE SUMMARY                    │
│                                           ││ - Files under db/migrations are owned by  │
│                                           ││ the DBA team.                             │
└───────────────────────────────────────────┘└───────────────────────────────────────────┘
```

That session is made up. Run `amnesia demo` to try it.

## Install

Download the file for your system from the
[latest release](https://github.com/pllinasv/amnesia/releases/latest), unpack it and run `amnesia`:

| System | File |
|---|---|
| Linux | `amnesia-x86_64-unknown-linux-musl.tar.gz` |
| Linux on ARM | `amnesia-aarch64-unknown-linux-musl.tar.gz` |
| macOS, Apple silicon | `amnesia-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `amnesia-x86_64-apple-darwin.tar.gz` |
| Windows | `amnesia-x86_64-pc-windows-msvc.zip` |

The binaries are not signed. If macOS blocks a browser download, run
`xattr -d com.apple.quarantine amnesia` on it.

Or build it with [Rust](https://rustup.rs) 1.88 or newer:

```bash
cargo install --git https://github.com/pllinasv/amnesia
```

## Use

```bash
amnesia                    # browse your sessions
amnesia stats              # totals for all sessions, safe to share
amnesia list               # sessions that were compacted
amnesia report             # what the last compaction lost
amnesia report 87f5 -n 2   # second compaction of the session starting with 87f5
amnesia report --restore   # a note with the missing details, to paste into Claude
```

In the interface, `c` copies the missing details as a note you can paste back into the session.

`amnesia stats` prints counts only, never text, file names or project names. `amnesia report` prints
your own messages, so read it before sharing.

## What I found in my logs

I expected Claude Code to lose my instructions. It mostly didn't:

```
12 compactions in 3 sessions, 308k → 24k tokens on average

In the summary            kept  unclear  missing
Rules you gave              18        0        0
Decisions you made           4        0        0
Things you asked for       159        4        0
Files changed               74        0        3
Failed attempts              0        3        4

Next 30 tool calls          after compacting   ordinary point
Seen files reopened                     10.8              6.6
Tokens spent on that                    6264             2391
Only 9 compactions could be compared, so read this loosely.
```

The summaries quote most user messages word for word. What disappears is the output of tools, so
Claude reopens some files. That cost about 4,000 extra tokens per compaction, small next to the
context it frees.

This is **one person's data, mostly from one long session**. If yours looks different, please open
an issue with the output of `amnesia stats`.

## How it decides

- **Rules, requests and decisions** are compared with each passage of the summary. Rare words count
  for more. Rules are sentences with words like "never", "always" or "only".
- **Files** are looked up by name. Files that Claude Code attaches again count as kept.
- **Failed attempts** are shell commands that ended in an error and did not succeed later.
- **Reopened files** are ones viewed in the 120 tool calls before a compaction and viewed again in
  the 30 after it, unless they were written in between. The same count at every other point in the
  session is the "ordinary" column.

## Limits

- It compares words, not meaning. "Do not touch the legacy folder" is reported missing if the summary
  says "legacy/ is off limits". The closest passage is always shown so you can judge.
- If you write in one language and the summary is in another, details may look lost when they are not.
- "Files changed" covers Claude's edit tools, not files changed by shell commands.
- Token counts for reopened files are estimates: four characters per token, 1,500 per image.
- Only Claude Code is supported. In the Codex log I checked, the summary is encrypted.
- The log format is undocumented, so a Claude Code update can break this.

## Develop

```bash
cargo test
cargo clippy --all-targets -- -D warnings
python3 assets/make_demo.py   # rebuild the demo session
```

`cargo test --release unrelated_sessions -- --ignored --nocapture` compares details from one of your
projects with summaries from another, where "kept" is almost always a mistake.

## Licence

MIT. Not made or endorsed by Anthropic.
