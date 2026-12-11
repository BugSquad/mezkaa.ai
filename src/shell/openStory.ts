import type { Story } from "../types";

/** The Board story a created ticket's card points at: matched by file, then
 * by id; null when it no longer exists (Undo deleted it). */
export function storyFileToOpen(
  stories: Story[],
  target: { story_file: string; story_id: string },
): string | null {
  const byFile = target.story_file ? stories.find((s) => s.file === target.story_file) : undefined;
  if (byFile) return byFile.file;
  const byId = target.story_id ? stories.find((s) => s.id === target.story_id) : undefined;
  return byId ? byId.file : null;
}

/** What the Board records as loaded when it has no component to load: the
 * empty key once the project's detail is there (a project without components,
 * so a pending "open story" request clears), null while that detail has not
 * arrived (just after a switch to the project, so the request waits for the
 * real load). */
export function nothingToLoadKey(detailLoaded: boolean): string | null {
  return detailLoaded ? "" : null;
}
