#!/usr/bin/env python3
"""Generate a deterministic vault for DataviewJS rendering benchmarks.

The vault resembles a personal journal that DataviewJS dashboards report on:
daily notes with frontmatter, time-log list items carrying inline fields,
nested children, and tasks; project notes that the journal links to; and
dashboards whose scripts read `dv.pages()`, `file.lists`, `file.tasks`,
frontmatter, and links the way real vaults do. The three "Due" dashboards
ask one task question through DataviewJS, DQL, and a Tasks query; "Inline"
has no queries, only inline expressions, a Meta Bind view, and an embed,
which read single notes.

Usage: generate_dataviewjs_vault.py <output-dir> [--days N] [--projects N]
"""
import argparse
import os
import random
import shutil
from datetime import date, timedelta

CATEGORIES = ["work", "study", "admin", "health", "social"]
MOODS = ["good", "ok", "tired", "great"]
TAGS = ["journal", "focus", "travel", "remote", "office"]

DASHBOARDS = {
    "Time Report.md": """---
report-year: 2025
---
# Time report

```dataviewjs
const minutes = (start, end) => {
  const [sh, sm] = String(start).split(":").map(Number);
  const [eh, em] = String(end).split(":").map(Number);
  return (eh * 60 + em) - (sh * 60 + sm);
};
const rows = new Map();
for (const page of dv.pages('"Journal"')) {
  const month = page.file.day ? page.file.day.toFormat("yyyy-MM") : page.file.name.slice(0, 7);
  for (const item of page.file.lists) {
    if (!item.start || !item.end) continue;
    const key = `${month}|${item.category ?? "none"}`;
    rows.set(key, (rows.get(key) ?? 0) + minutes(item.start, item.end));
  }
}
dv.table(["Month", "Category", "Hours"],
  [...rows.entries()].sort().map(([key, total]) => [...key.split("|"), (total / 60).toFixed(1)]));
```
""",
    "Open Tasks.md": """# Open tasks

```dataviewjs
const open = dv.pages('"Journal"').file.tasks.where((task) => !task.completed);
dv.paragraph(`${open.length} open tasks`);
for (const group of open.groupBy((task) => task.link).sort((group) => group.key, "desc").limit(30)) {
  dv.header(3, group.key);
  dv.taskList(group.rows, false);
}
```
""",
    "Projects.md": """# Projects

```dataviewjs
const pages = dv.pages('"Projects"');
dv.table(["Project", "Status", "Owner", "Mentions", "Last mention"],
  pages.sort((page) => page.file.inlinks.length, "desc").map((page) => {
    const days = page.file.inlinks.map((link) => dv.page(link.path)?.file.day).where((day) => day);
    return [page.file.link, page.status, page.owner, page.file.inlinks.length,
            days.length ? days.sort().last().toFormat("yyyy-MM-dd") : "-"];
  }));
```
""",
    "Moods.md": """# Moods

Days logged: `$= dv.pages('"Journal"').length`
Good days: `$= dv.pages('"Journal"').where((page) => page.mood === "good").length`

```dataviewjs
const byMood = dv.pages('"Journal"').groupBy((page) => page.mood);
dv.list(byMood.map((group) => `${group.key}: ${group.rows.length} days, ${
  group.rows.file.lists.where((item) => item.children.length > 0).length} items with notes`));
const tags = dv.pages('#focus').file.frontmatter.tags.distinct();
dv.paragraph(`Tags on focus days: ${tags.array().join(", ")}`);
```
""",
    # One question asked three ways, so the routes can be compared: open
    # tasks due on one day, through DataviewJS, DQL, and a Tasks query.
    "Due JS.md": """# Due (DataviewJS)

```dataviewjs
dv.taskList(dv.pages('"Journal"').file.tasks
  .where((task) => !task.completed && task.due && task.due.toISODate() === "2024-03-10"), false);
```
""",
    "Due DQL.md": """# Due (DQL)

```dataview
TASK FROM "Journal" WHERE !completed AND due = date(2024-03-10)
```
""",
    "Due Tasks.md": """# Due (Tasks)

```tasks
not done
due on 2024-03-10
path includes Journal/
```
""",
    # No queries: what it reads are single notes.
    "Inline.md": """---
status: review
---
# Inline

Status `= this.status`, project `= [[Project 01]].status` owned by `= [[Project 01]].owner`.

View `VIEW[{status}]`.

![[Project 01]]
""",
}


def journal_note(day, index, projects, rng):
    tags = sorted(rng.sample(TAGS, rng.randint(1, 3)))
    lines = [
        "---",
        f"date: {day.isoformat()}",
        f"mood: {rng.choice(MOODS)}",
        f"tags: [{', '.join(tags)}]",
        f"energy: {rng.randint(1, 5)}",
        "---",
        f"# {day.strftime('%A, %d %B %Y')}",
        "",
        "## Log",
        "",
    ]
    hour = 8
    for entry in range(rng.randint(4, 9)):
        start = f"{hour:02d}:{rng.choice(['00', '15', '30', '45'])}"
        hour += rng.randint(1, 2)
        end = f"{min(hour, 23):02d}:{rng.choice(['00', '15', '30', '45'])}"
        project = rng.choice(projects)
        category = rng.choice(CATEGORIES)
        lines.append(
            f"- Worked on [[{project}]] [start:: {start}] [end:: {end}] "
            f"[category:: {category}]"
        )
        for child in range(rng.randint(0, 3)):
            lines.append(f"    - Note {child + 1} about {project.lower()} #detail")
            if rng.random() < 0.3:
                lines.append(f"        - Follow-up for entry {entry + 1}")
    lines += ["", "## Tasks", ""]
    for task in range(rng.randint(2, 6)):
        status = "x" if rng.random() < 0.6 else " "
        due = (day + timedelta(days=rng.randint(1, 14))).isoformat()
        lines.append(f"- [{status}] Task {task + 1} for [[{rng.choice(projects)}]] 📅 {due}")
        if rng.random() < 0.25:
            sub = "x" if rng.random() < 0.5 else " "
            lines.append(f"    - [{sub}] Subtask of task {task + 1}")
    lines += ["", "## Notes", "", f"Day {index + 1}. " + "Some reflective prose. " * 8, ""]
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("output")
    parser.add_argument("--days", type=int, default=730)
    parser.add_argument("--projects", type=int, default=40)
    args = parser.parse_args()

    if os.path.exists(args.output):
        shutil.rmtree(args.output)
    rng = random.Random(42)
    projects = [f"Project {number:02d}" for number in range(1, args.projects + 1)]

    os.makedirs(os.path.join(args.output, ".vulcan"))
    with open(os.path.join(args.output, ".vulcan", "config.toml"), "w") as handle:
        handle.write("[dataview]\nenable_inline_dataview_js = true\n")
    os.makedirs(os.path.join(args.output, "Projects"))
    for number, name in enumerate(projects):
        status = ["active", "paused", "done"][number % 3]
        with open(os.path.join(args.output, "Projects", f"{name}.md"), "w") as handle:
            handle.write(f"---\nstatus: {status}\nowner: Person {number % 7}\n---\n# {name}\n")

    os.makedirs(os.path.join(args.output, "Journal"))
    first = date(2024, 1, 1)
    for index in range(args.days):
        day = first + timedelta(days=index)
        with open(os.path.join(args.output, "Journal", f"{day.isoformat()}.md"), "w") as handle:
            handle.write(journal_note(day, index, projects, rng))

    os.makedirs(os.path.join(args.output, "Dashboards"))
    for name, contents in DASHBOARDS.items():
        with open(os.path.join(args.output, "Dashboards", name), "w") as handle:
            handle.write(contents)


if __name__ == "__main__":
    main()
