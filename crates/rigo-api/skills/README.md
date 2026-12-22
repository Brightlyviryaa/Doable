# Skills of Doable

Every AI that builds in Doable can use these. Each is a folder with a `SKILL.md`,
which begins with its name and with what it is for:

```markdown
---
name: "inbuilt-database"
description: "Use the per-app database. Triggers on: database, save records, CRUD, tables."
---

# What the AI reads when it decides to use the skill
```

The AI decides by the `description`, so put in it the words that users say.
Other files in the folder come along.

They are a part of the program: a new file has to be listed in
`crates/rigo-api/src/turn/skills.rs`.

## Without a new build

Put a folder like that, or just a Markdown file, into `skills/own` in `DATA_DIR`
(or into `own` in `DOABLE_SKILLS_DIR`, if that is set). A Markdown file becomes a
folder when the next message is sent. Its description is then its title and its
first line, which you may want to improve. The next message to the AI already uses
it.
