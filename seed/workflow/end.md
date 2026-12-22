---
description: End a session — write today's session note to the shared context.
---
1. `hive_whoami` for your developer's name.
2. Write `sessions/YYYY-MM-DD-name.md` (today's date; the name in lowercase with dashes) with front matter `id: "YYYY-MM-DD-name"`, `title: "..."`, `summary: "..."` and `status: "done"` (keep every value quoted), then the sections **Done** (tickets and what shipped), **Decisions**, **Current state** and **Next**. If that file already exists, `hive_read` it and extend it instead.
3. Running `end` is the approval: do not ask. `hive_write` the note (passing `base` if it already existed) with the message `session: YYYY-MM-DD name`, show what was saved, and stop.
