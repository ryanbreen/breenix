# Breenix agent skills

This directory holds the skills that coding agents use when working on Breenix. Each
subdirectory is one skill: a `SKILL.md` with its instructions, plus any helper scripts it needs.
The repository's working rules live in [`CLAUDE.md`](../../CLAUDE.md), which `AGENTS.md`
links to; where a skill and that file disagree, that file wins.

## Installing them in Claude Code

The repository is a local plugin marketplace (`.claude-plugin/marketplace.json`). From a
checkout of the repository:

```bash
/plugin marketplace add .
/plugin install breenix-development@breenix-skills
```

## Skills

### breenix-development

| Skill | Use it for |
|---|---|
| `breenix-gdb-chat` | Conversational GDB sessions; the implementation lives in [`tools/gdb-chat/`](../../tools/gdb-chat/). |
| `breenix-interrupt-syscall-development` | The rules for interrupt, syscall, context-switch and timer code. |
| `breenix-log-analysis` | Searching serial output and logs for markers, faults and panics. |
| `breenix-memory-debugging` | Page faults, allocator problems, page tables and stack overflows. |

## Notes

- Breenix runs no builds or tests in hosted CI. Every check runs locally, so no skill here
  creates or edits workflow files.
- Kernel tracing comes before logging: see the tracing section of `CLAUDE.md`.
- Each skill's helper scripts locate the repository root from their own path, so run them from
  anywhere inside the checkout.
