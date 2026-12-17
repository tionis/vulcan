import { describe, expect, it } from "vitest";
import { choosable, hubUrl, openQuestions, sendAfter, touches, type Post } from "./hub";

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
