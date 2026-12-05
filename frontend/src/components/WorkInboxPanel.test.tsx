import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { WorkInboxPanel } from "./WorkInboxPanel";

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it("links the exact question and result, using the saved version of each file", async () => {
  const hash = "a".repeat(64);
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(Response.json({
    attention: [{ id: "ask-1", session: "letters", turn: "active", title: "Write a letter", kind: "question", detail: "Answer a question" }],
    results: [{
      id: "scheduled-1", session: "report", turn: "past", title: "Daily report",
      channel: "email", delivery: "pending_review", files: [
        { path: "workspace/outputs/Report.pdf", sha256: hash },
        { path: "artifacts/Overwritten.pdf", sha256: null },
        { path: "artifacts/Archived.pdf", sha256: hash, href: "/api/personal/files/file-1" },
      ],
    }],
    phone_available: true,
  })));

  render(<WorkInboxPanel />);
  expect(await screen.findByRole("link", { name: "Answer question" })).toHaveAttribute("href", "/?session=letters&workItem=ask-1&turn=active&focus=question");
  expect(screen.getByRole("link", { name: "Open result" })).toHaveAttribute("href", "/?session=report&workItem=scheduled-1&turn=past&focus=result");
  expect(screen.getByRole("link", { name: "Report.pdf" })).toHaveAttribute("href", "/api/sessions/report/files/workspace/outputs/Report.pdf?sha256=" + hash);
  expect(screen.getByText("Gmail · Send needs review")).toBeVisible();
  expect(screen.getByText("Saved version unavailable")).toBeVisible();
  expect(screen.getByText("Available in Personal")).toBeVisible();
  expect(screen.queryByRole("link", { name: /Overwritten|Archived/ })).toBeNull();
});

it("keeps the last snapshot after a transient error and clears it after access expires", async () => {
  const data = { attention: [{ id: "review", session: "session", turn: "turn", title: "Private task", kind: "approval", detail: "Review an approval" }], results: [], phone_available: true };
  const fetch = vi.fn().mockResolvedValueOnce(Response.json(data))
    .mockResolvedValueOnce(new Response(null, { status: 503 }))
    .mockResolvedValueOnce(new Response(null, { status: 403 }));
  vi.stubGlobal("fetch", fetch);
  render(<WorkInboxPanel />);
  expect(await screen.findByText("Private task")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  expect(await screen.findByText(/Showing the last available status/)).toBeVisible();
  expect(screen.getByText("Private task")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  expect(await screen.findByText(/Couldn’t load the inbox/)).toBeVisible();
  expect(screen.queryByText("Private task")).toBeNull();
  expect(fetch.mock.calls.every(([url, options]) => url === "/api/work-inbox" && !options.method)).toBe(true);
});
