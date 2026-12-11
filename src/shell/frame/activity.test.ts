import { describe, it, expect } from "vitest";
import { activityView } from "./activity";

describe("activityView", () => {
  it("names each activity with its exact label", () => {
    expect(activityView("planning")).toEqual({ kind: "planning", label: "Planning" });
    expect(activityView("coding")).toEqual({ kind: "coding", label: "Writing code" });
    expect(activityView("reviewing")).toEqual({ kind: "reviewing", label: "Reviewing" });
    expect(activityView("working")).toEqual({ kind: "working", label: "Working" });
  });

  it("is null for an absent or unknown value", () => {
    expect(activityView(null)).toBeNull();
    expect(activityView(undefined)).toBeNull();
    expect(activityView("")).toBeNull();
    expect(activityView("Planning")).toBeNull();
    expect(activityView("idle")).toBeNull();
    expect(activityView("toString")).toBeNull();
  });
});
