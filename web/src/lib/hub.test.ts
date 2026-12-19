import { describe, expect, it } from "vitest";
import {
  appendPage,
  askBadge,
  choosable,
  hubUrl,
  newestShown,
  openQuestions,
  sendAfter,
  settledLine,
  sortNeedsMe,
  touches,
  undoSeconds,
  type Ask,
  type Post,
} from "./hub";

const ask = (id: string, extra: Partial<Ask> = {}): Ask => ({
  id,
  thread: "t1",
  thread_title: "Release",
  position: 1,
  state_position: 1,
  asker: { display: "agent", grant: "agent" },
  to: "human:eric",
  type: "decision",
  title: "Ship?",
  buttons: ["Ship", "Wait"],
  text: true,
  deadline: "2026-12-20T10:00:00Z",
  urgency: "normal",
  state: "pending",
  settled: false,
  created_at: "2026-12-17T10:00:00Z",
  ...extra,
});

describe("asks", () => {
  it("sorts Needs me by deadline, then urgency, then age", () => {
    const sorted = sortNeedsMe([
      { ask: ask("late", { deadline: "2026-12-21T10:00:00Z" }) },
      { ask: ask("old", { created_at: "2026-12-16T10:00:00Z" }) },
      { ask: ask("urgent", { urgency: "urgent" }) },
      { ask: ask("new") },
    ]);
    expect(sorted.map((entry) => entry.ask.id)).toEqual(["urgent", "old", "new", "late"]);
  });

  it("counts down the five seconds an answer can be taken back", () => {
    const answered = ask("a", {
      state: "answered",
      answer: {
        choice: "Ship",
        by: { display: "eric", grant: "web@box", human: "eric" },
        via: "web",
        at: "2026-12-17T10:00:00Z",
        retract_until: "2026-12-17T10:00:05Z",
      },
    });
    const at = (time: string): number => Date.parse(time);
    expect(undoSeconds(answered, at("2026-12-17T10:00:00Z"))).toBe(5);
    expect(undoSeconds(answered, at("2026-12-17T10:00:04.5Z"))).toBe(1);
    expect(undoSeconds(answered, at("2026-12-17T10:00:06Z"))).toBe(0);
    expect(undoSeconds(ask("p"), at("2026-12-17T10:00:00Z"))).toBe(0);
    expect(settledLine(answered)).toBe("✅ Ship · eric, via web");
  });

  it("reads settled asks as one line and badges each type", () => {
    expect(settledLine(ask("w", { state: "withdrawn", reason: "session ended" }))).toBe(
      "↩ Withdrawn: session ended",
    );
    expect(settledLine(ask("e", { state: "expired" }))).toBe("⌛ Expired");
    expect(
      settledLine(
        ask("l", {
          type: "permission",
          state: "answered",
          answer: { choice: "Allow", by: { display: "eric", grant: "web" }, at: "", retract_until: "" },
          outcome: { outcome: "lapsed", at: "" },
        }),
      ),
    ).toBe("Allow lapsed");
    expect(
      settledLine(
        ask("d", {
          type: "permission",
          state: "answered",
          answer: { choice: "Deny", by: { display: "eric", grant: "web" }, at: "", retract_until: "" },
        }),
      ),
    ).toBe("⛔ Deny · eric");
    expect(askBadge("permission")).toBe("🔐 Permission");
    expect(askBadge("ack")).toBe("☑️ Ack");
  });
});

const post = (id: string, extra: Partial<Post> = {}): Post => ({
  id,
  position: 1,
  thread: "t1",
  sender: { display: "agent", grant: "agent" },
  kind: "message",
  body: "",
  priority: "normal",
  time: "2026-12-17T10:00:00Z",
  ...extra,
});

describe("hub helpers", () => {
  it("addresses the hub API beside the app, for one vault", () => {
    const url = hubUrl(new URL("https://wiki.example/mcp/app/"), "grimoire", "threads/a b", {
      limit: "5",
    });
    expect(url.href).toBe(
      "https://wiki.example/mcp/hub/api/threads/a%20b?vault=grimoire&limit=5",
    );
  });

  it("sends now unless a valid time is chosen", () => {
    expect(sendAfter("")).toBeNull();
    expect(sendAfter("nonsense")).toBeNull();
    expect(sendAfter("2026-12-24T09:30")).toBe(new Date("2026-12-24T09:30").toISOString());
  });

  it("finds questions nobody answered", () => {
    const posts = [
      post("q1", { expects_reply: true }),
      post("q2", { expects_reply: true }),
      post("a1", { reply_to: "q1" }),
    ];
    expect(openQuestions(posts).map((each) => each.id)).toEqual(["q2"]);
  });

  it("refreshes a thread only for its own events", () => {
    const event = { type: "post.created", data: { thread: "t1" } };
    expect(touches(event, null)).toBe(true);
    expect(touches(event, "t1")).toBe(true);
    expect(touches(event, "t2")).toBe(false);
  });
});

describe("choosable", () => {
  const question = post("q", { expects_reply: true, choices: ["Ship", "Wait"] });

  it("offers the latest open question's choices", () => {
    expect(choosable([question], "open")?.id).toBe("q");
    expect(choosable([question], "resolved")).toBeNull();
  });

  it("stops once answered or superseded", () => {
    const answer = post("a", { answer: { post: "q", choice: "Ship" } });
    expect(choosable([question, answer], "open")).toBeNull();
    const newer = post("n", { expects_reply: true });
    expect(choosable([question, newer], "open")).toBeNull();
  });
});

describe("newestShown", () => {
  it("is the newest position on the page, or null for an empty page", () => {
    expect(newestShown([{ position: 5 }, { position: 9 }, { position: 7 }])).toBe(9);
    expect(newestShown([])).toBeNull();
  });
});

describe("appendPage", () => {
  it("adds the next page's posts once and takes its paging", () => {
    const thread = { id: "t" } as never;
    const post = (id: string, position: number) => ({ id, position }) as never;
    const merged = appendPage(
      { thread, posts: [post("a", 1), post("b", 2)], next_after: 2, has_more: true },
      { thread, posts: [post("b", 2), post("c", 3)], next_after: null, has_more: false, read_only: true },
    );
    expect(merged.read_only).toBe(true);
    expect(merged.posts.map((each: { id: string }) => each.id)).toEqual(["a", "b", "c"]);
    expect(merged.has_more).toBe(false);
  });
});
