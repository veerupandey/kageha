import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { App } from "../personal/main";

const first = "00000000-0000-4000-8000-000000000001";
const second = "00000000-0000-4000-8000-000000000002";
const stateKey = "personal-oauth-instagram";
const draftKey = "personal-oauth-instagram-draft";

function setup(signedIn = true) {
  const callbacks: object[] = [];
  vi.stubGlobal("fetch", vi.fn(async (url: string, request: RequestInit) => {
    const input = JSON.parse(String(request.body));
    if (url.endsWith("/start")) return Response.json({ challenge: "existing-owner" });
    if (url.endsWith("/verify")) {
      signedIn = true;
      return Response.json({});
    }
    switch (input.op) {
      case "list": return signedIn
        ? Response.json({ errands: [], preferences: [], line: "+16045550100" })
        : Response.json({ error: "Sign in" }, { status: 403 });
      case "connections": return Response.json({ connections: [] });
      case "capabilities": return Response.json({ models: [] });
      case "email_commands": return Response.json({ accounts: [], state: "unconfigured" });
      case "instagram_callback":
        callbacks.push(input);
        return Response.json({});
      case "instagram_status": return Response.json({
        configured: true,
        connected: true,
        username: "example",
        canPublish: true,
        drafts: [
          { id: first, version: first, caption: "First carousel copy", photos: [], state: "draft" },
          { id: second, version: second, caption: "Second carousel copy", photos: [], state: "draft" },
        ],
      });
      default: throw Error(`Unexpected desk operation ${input.op}`);
    }
  }));
  return callbacks;
}

afterEach(() => {
  cleanup();
  history.replaceState(null, "", "/");
  sessionStorage.clear();
  vi.unstubAllGlobals();
});

it("opens the exact saved draft without consuming a pending Meta sign-in, and follows a newer draft link", async () => {
  const callbacks = setup();
  sessionStorage.setItem(stateKey, "pending-meta-state");
  history.replaceState(null, "", `/personal/#instagram=${first}`);
  render(<App />);
  expect(await screen.findByText("First carousel copy")).toBeVisible();
  expect(screen.queryByText("Second carousel copy")).not.toBeInTheDocument();
  expect(screen.queryByText(/Meta sign-in did not finish/)).not.toBeInTheDocument();
  expect(location.hash).toBe(`#instagram=${first}`);
  expect(sessionStorage.getItem(stateKey)).toBe("pending-meta-state");
  expect(callbacks).toEqual([]);

  history.pushState(null, "", `#instagram=${second}`);
  fireEvent(window, new HashChangeEvent("hashchange"));
  expect(await screen.findByText("Second carousel copy")).toBeVisible();
  expect(screen.queryByText("First carousel copy")).not.toBeInTheDocument();
});

it("keeps the exact draft while its owner signs in to Personal Desk", async () => {
  const callbacks = setup(false);
  history.replaceState(null, "", `/personal/#instagram=${second}`);
  render(<App />);
  fireEvent.change(await screen.findByLabelText("Phone number"), { target: { value: "+16045550100" } });
  fireEvent.click(screen.getByRole("button", { name: "Continue" }));
  fireEvent.change(await screen.findByLabelText("Verification code"), { target: { value: "123456" } });
  fireEvent.click(screen.getByRole("button", { name: "Verify and open desk" }));

  expect(await screen.findByText("Second carousel copy")).toBeVisible();
  expect(screen.queryByText("First carousel copy")).not.toBeInTheDocument();
  expect(location.hash).toBe(`#instagram=${second}`);
  expect(callbacks).toEqual([]);
});

it("processes Meta's genuine return once and restores the draft selected before sign-in", async () => {
  const callbacks = setup();
  history.replaceState(null, "", "/personal/#instagram=1&state=verified-state&code=meta-code");
  sessionStorage.setItem(stateKey, "verified-state");
  sessionStorage.setItem(draftKey, second);
  render(<App />);
  expect(await screen.findByText("Second carousel copy")).toBeVisible();
  expect(screen.queryByText("First carousel copy")).not.toBeInTheDocument();
  expect(location.hash).toBe(`#instagram=${second}`);
  expect(callbacks).toEqual([{ op: "instagram_callback", state: "verified-state", code: "meta-code" }]);
  expect(sessionStorage.getItem(stateKey)).toBeNull();
  expect(sessionStorage.getItem(draftKey)).toBeNull();
});

it("rejects a Meta return with mismatched state and clears callback parameters", async () => {
  const callbacks = setup();
  history.replaceState(null, "", "/personal/#instagram=1&state=wrong-state&code=meta-code");
  sessionStorage.setItem(stateKey, "verified-state");
  sessionStorage.setItem(draftKey, second);
  render(<App />);
  expect(await screen.findByText(/Meta sign-in did not finish/)).toBeVisible();
  await screen.findByText("Instagram drafts");
  expect(location.hash).toBe("#settings");
  expect(callbacks).toEqual([]);
  expect(sessionStorage.getItem(stateKey)).toBeNull();
  expect(sessionStorage.getItem(draftKey)).toBeNull();
});
