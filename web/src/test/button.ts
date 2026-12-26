import { expect } from "vitest";

/** the opening tag of the button with this label */
export const button = (html: string, label: string) => {
  const match = (html.match(/<button\b[^>]*>.*?<\/button>/gs) ?? []).find((b) => b.replace(/<[^>]+>/g, "").trim() === label);
  expect(match, label).toBeDefined();
  return match!.slice(0, match!.indexOf(">"));
};
