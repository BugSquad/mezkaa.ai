import { describe, it, expect } from "vitest";
import type { Story } from "../types";
import { nothingToLoadKey, storyFileToOpen } from "./openStory";

const st = (id: string, file: string) => ({ id, file } as unknown as Story);
const stories = [st("A-1", "/p/.mezkaa/stories/A-1.md"), st("A-2", "/p/.mezkaa/stories/A-2.md")];

describe("storyFileToOpen", () => {
  it("matches by file", () => {
    expect(storyFileToOpen(stories, { story_file: "/p/.mezkaa/stories/A-2.md", story_id: "" })).toBe("/p/.mezkaa/stories/A-2.md");
  });
  it("falls back to the id", () => {
    expect(storyFileToOpen(stories, { story_file: "", story_id: "A-1" })).toBe("/p/.mezkaa/stories/A-1.md");
  });
  it("is null when the story is gone", () => {
    expect(storyFileToOpen(stories, { story_file: "/x/gone.md", story_id: "GONE" })).toBeNull();
    expect(storyFileToOpen(stories, { story_file: "", story_id: "" })).toBeNull();
  });
});

describe("nothingToLoadKey", () => {
  it("counts an empty Board as loaded only once the project's detail is there", () => {
    // A project with no components: loaded, so a pending request clears.
    expect(nothingToLoadKey(true)).toBe("");
    // The project was just switched to and its detail has not arrived: not
    // loaded, so a request to open a ticket waits for the real load.
    expect(nothingToLoadKey(false)).toBeNull();
  });
});
