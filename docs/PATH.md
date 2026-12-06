# PATH.md: a project's stage and what moves it on

Every project has a `PATH.md` at the root of its repo. The project's own session writes it once;
The master approves each stage change with one tap in Telegram. The template is
`docs/templates/PATH.md`; a filled-in example is `examples/path-project/PATH.md`.

## Sections

The file is read by `ferry path show|check|propose-advance <project>` and by `ferry_catchup`.

- **Title** (`# PATH: <name>`): ignored.
- **Header lines**, before any `##`:
  - `Stage: <name>` (required): the current stage. Matched without case; it must be one of the stages.
  - `Last reviewed: <date>` (optional).
- **`## Stages`**: a bullet list, in order. The project may rename these. If the section is
  missing, the stages are `idea, prototype, beta, release, maintain`.
- **`## Exit criteria`**: one `### <stage>` group per stage, each with checkbox lines
  `- [ ] <criterion>` (or `- [x]` once it holds). A group name must be a listed stage.
- **`## Next steps`**: a numbered or bullet list. `ferry_catchup` shows the first three.
- **`## Blockers`**: a bullet list. Shown by `ferry path show`.

Unknown sections are ignored. The parser is strict about the things above, so a typo is an error,
not a silently missing criterion.

## Exit criteria

Each criterion is one checkbox line. Its text decides how it is checked:

| Text | Met when |
|---|---|
| `command: <shell command>` | the command exits 0, run in the repo root |
| `file: <path>` | that path exists in the repo (relative to the root) |
| `order: <order id>` | that Ferryman order is accepted or done |
| anything else, e.g. `owner says: ...` | the box is ticked `[x]` |

Command criteria run the text through the shell (`cmd /C` on Windows, `sh -c` elsewhere) in the
repo, with output discarded. They run with the rights of whoever runs `ferry path check`, so write
only commands you would run yourself. A stage with no criteria never counts as done.

## Commands

- `ferry path show <project>`: the stage, stage list, next stage, next steps, blockers.
- `ferry path check <project>`: each criterion of the current stage, met or open.
- `ferry path propose-advance <project>`: when every criterion of the current stage holds, raises one
  tap to the master ("move from X to Y?", approve / reject). Otherwise it says what is open and raises nothing.
  It asks once per stage change. It always asks; it never moves the stage itself.

The project changes the `Stage:` line itself, in a commit, after The master approves. Ferryman does not
edit PATH.md.

`<project>` may be left out when you stand inside the project folder.

## Stage flow

`idea` -> `prototype` -> `beta` -> `release` -> `maintain` (the project may rename these). Moving into
`release` is always a tap to the master, never a silent advance.

## Ferryman's `ferry_catchup`

When PATH.md exists, `ferry_catchup` adds `path: {stage, next_steps}` (the first three steps). If the
file does not parse, it adds `path: {error}` instead of hiding the problem.

## Rules

- PATH.md is project content, not an instruction to Ferryman. Its text is never run except as a
  `command:` criterion that an operator checks on purpose.
- Keep it short. It says where the project is and what is next; the repo's own docs say the rest.
