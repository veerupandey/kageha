import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { App } from "../personal/main";

afterEach(() => {
  cleanup();
  history.replaceState(null, "", "/");
  sessionStorage.clear();
  vi.unstubAllGlobals();
});

it("keeps saved sign-ins distinct from verified provider access", async () => {
  const checkedAt = Date.now();
  const state = (state: string) => ({ state, checkedAt });
  const accessRequests: string[] = [];
  const fetch = vi.fn(async (_url: string, request: RequestInit) => {
    const { op, connection } = JSON.parse(String(request.body));
    if (op === "list") {
      return Response.json({ errands: [], preferences: [], muted: false, monitoring: false, line: "+16045550100" });
    }
    if (op === "connections") return Response.json({ connections: [
      { name: "gmail", configured: true, connected: true },
      { name: "google-calendar", configured: true, connected: true, readAccess: state("provider_disabled") },
      { name: "google-drive", configured: true, connected: true, readAccess: state("ready") },
    ] });
    if (op === "check_connection_access") {
      accessRequests.push(connection);
      return Response.json({ access: state(connection === "gmail" ? "ready" : "reconnect") });
    }
    if (op === "capabilities") return Response.json({ models: [], current: "", pinned: false, imageReady: null });
    if (op === "instagram_status") return Response.json({ configured: false, connected: false, drafts: [] });
    throw new Error(`Unexpected op ${op}`);
  });
  vi.stubGlobal("fetch", fetch);
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "Preferences & connections" }));
  const gmail = within((await screen.findByText("Gmail")).closest(".row") as HTMLElement);
  const calendar = within(screen.getByText("Google Calendar").closest(".row") as HTMLElement);
  const drive = within(screen.getByText("Google Drive").closest(".row") as HTMLElement);
  expect(gmail.getByText("Signed in · read access unchecked")).toBeVisible();
  expect(calendar.getByText("Google Calendar API is disabled for this Google Cloud project.")).toBeVisible();
  expect(calendar.getByText(/enable this API.*verify the existing sign-in/)).toBeVisible();
  expect(calendar.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
  expect(drive.getByText("File metadata read verified")).toBeVisible();
  expect(accessRequests).toEqual([]);

  fireEvent.click(gmail.getByRole("button", { name: "Check Gmail access" }));
  expect(await gmail.findByText("Mailbox read verified")).toBeVisible();
  await waitFor(() => expect(calendar.getByRole("button", { name: "Check Google Calendar access" })).toBeEnabled());
  fireEvent.click(calendar.getByRole("button", { name: "Check Google Calendar access" }));
  expect(await calendar.findByRole("button", { name: "Reconnect" })).toBeVisible();
  expect(calendar.getByText("Reconnect required for read access")).toBeVisible();
  expect(gmail.getByText("Mailbox read verified")).toBeVisible();
  expect(accessRequests).toEqual(["gmail", "google-calendar"]);
});

it.each(["personal","paired","expired"])("keeps the selected Calendar visible in recovery (%s)", async (mode) => {
  const recovery = "00000000-0000-4000-8000-000000000001";
  const label = "Google Calendar · work@example.test";
  const expired = mode === "expired", pairedWorkspace = mode === "paired";
  const accessRequests: object[] = [];
  const checkedAt = Date.now();
  history.replaceState(null, "", "/personal/#connection=google-calendar&recovery=" + recovery);
  vi.stubGlobal("fetch", vi.fn(async (_url: string, request: RequestInit) => {
    const payload = JSON.parse(String(request.body));
    if (payload.op === "list") return Response.json({ errands: [], preferences: [], line: "+16045550100" });
    if (payload.op === "connections") return Response.json({ connections: [{
      name: "google-calendar", configured: true, connected: !expired, label, pairedWorkspace,
      calendarOutageRecovery: !pairedWorkspace, needsReconnect: expired,
      readAccess: expired ? undefined : { state: "provider_disabled", checkedAt },
    }] });
    if (payload.op === "check_connection_access") {
      accessRequests.push(payload);
      return Response.json({ access: { state: expired ? "reconnect" : "ready", checkedAt }, resume_requested: !expired });
    }
    if (payload.op === "capabilities") return Response.json({ models: [] });
    if (payload.op === "instagram_status") return Response.json({ configured: false, connected: false, drafts: [] });
    throw new Error(`Unexpected op ${payload.op}`);
  }));
  render(<App />);
  const calendar = within((await screen.findByText(label)).closest(".row") as HTMLElement);
  if (pairedWorkspace) {
    expect(calendar.getByText(/Reconnect this Google Calendar account/)).toBeVisible();
    expect(calendar.getByRole("link", { name: "Open workspace" })).toBeVisible();
    expect(accessRequests).toEqual([]);
  } else {
    if (expired) expect(calendar.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
    fireEvent.click(calendar.getByRole("button", { name: `Check ${label} access` }));
    if (expired) expect(await calendar.findByRole("button", { name: "Reconnect" })).toBeVisible();
    else expect(await screen.findByText(/Resume queued/)).toBeVisible();
    expect(accessRequests).toEqual([{ op: "check_connection_access", connection: "google-calendar", recovery }]);
  }
});

it("uses the newest same-tab recovery link and keeps its account scope after Resume", async () => {
  const first = "00000000-0000-4000-8000-000000000001";
  const second = "2c447ed2-2b41-4a20-b7f0-dcbc8ea738e7";
  const requests: { op: string; connection?: string; recovery?: string }[] = [];
  const fetch = vi.fn(async (_url: string, request: RequestInit) => {
    const payload = JSON.parse(String(request.body));
    const { op, recovery } = payload;
    if (op === "list") return Response.json({ errands: [], preferences: [], line: "+16045550100" });
    if (op === "connections") {
      requests.push(payload);
      return Response.json({ connections: [{
        name: "gmail", configured: true, connected: false,
        accountEmail: recovery === second ? "newest@example.test" : "previous@example.test",
      }] });
    }
    if (op === "resume_connection" || op === "connect") {
      requests.push(payload);
      return Response.json({ resume_requested: op === "resume_connection" });
    }
    if (op === "capabilities") return Response.json({ models: [] });
    if (op === "instagram_status") return Response.json({ configured: false, connected: false, drafts: [] });
    throw new Error(`Unexpected op ${op}`);
  });
  vi.stubGlobal("fetch", fetch);
  const follow = (hash: string) => {
    history.replaceState(null, "", "/personal/" + hash);
    fireEvent(window, new HashChangeEvent("hashchange"));
  };
  render(<App />);
  expect(await screen.findByRole("button", { name: "My errands" })).toHaveAttribute("aria-current", "page");
  follow("#connection=gmail&recovery=" + first);
  expect(await screen.findByText("previous@example.test")).toBeVisible();
  expect(screen.getByRole("button", { name: "Preferences & connections" })).toHaveAttribute("aria-current", "page");
  follow("#connection=gmail&recovery=" + second);
  expect(await screen.findByText("newest@example.test")).toBeVisible();
  expect(screen.queryByText("previous@example.test")).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Resume this request" }));
  expect(await screen.findByText(/Resume queued/)).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Connect" }));
  await waitFor(() => expect(requests.at(-1)).toEqual({ op: "connect", connection: "gmail", recovery: second }));
  expect(requests.slice(0, 3)).toEqual([
    { op: "connections", connection: "gmail", recovery: first },
    { op: "connections", connection: "gmail", recovery: second },
    { op: "resume_connection", connection: "gmail", recovery: second },
  ]);
  follow("#settings");
  await waitFor(() => expect(requests.at(-1)).toEqual({ op: "connections" }));
  expect(screen.queryByRole("button", { name: "Resume this request" })).not.toBeInTheDocument();
});

it("ignores an older OAuth continuation after a newer scoped link opens", async () => {
  const gmail = "00000000-0000-4000-8000-000000000001";
  const drive = "2c447ed2-2b41-4a20-b7f0-dcbc8ea738e7";
  const state = "personal-fixture-oauth-state";
  const code = "temporary-google-code";
  sessionStorage.setItem("personal-oauth-gmail", state);
  sessionStorage.setItem("personal-recovery-gmail", gmail);
  history.replaceState(null, "", "/personal/#google=gmail&state=" + state + "&code=" + code);
  let finishCallback!: (response: Response) => void;
  const callback = new Promise<Response>(resolve => { finishCallback = resolve; });
  const scopedRequests: object[] = [];
  const fetch = vi.fn(async (_url: string, request: RequestInit) => {
    const payload = JSON.parse(String(request.body));
    if (payload.op === "google_callback") {
      expect(payload).toEqual({ op: "google_callback", connection: "gmail", state, code });
      return callback;
    }
    if (payload.op === "list") return Response.json({ errands: [], preferences: [], line: "+16045550100" });
    if (payload.op === "connections") {
      scopedRequests.push(payload);
      return Response.json({ connections: [{
        name: "google-drive", configured: true, contentRecovery: true, accountEmail: "scoped-drive@example.test",
      }] });
    }
    if (payload.op === "resume_connection") {
      scopedRequests.push(payload);
      return Response.json({ resume_requested: true });
    }
    if (payload.op === "capabilities") return Response.json({ models: [] });
    if (payload.op === "instagram_status") return Response.json({ configured: false, connected: false, drafts: [] });
    throw new Error(`Unexpected op ${payload.op}`);
  });
  vi.stubGlobal("fetch", fetch);
  render(<App />);
  await waitFor(() => expect(location.hash).toBe("#connection=gmail&recovery=" + gmail));
  history.replaceState(null, "", "/personal/#connection=google-drive&recovery=" + drive);
  fireEvent(window, new HashChangeEvent("hashchange"));
  finishCallback(Response.json({ resume_requested: true }));
  expect(await screen.findByText(/scoped-drive@example\.test/)).toBeVisible();
  expect(location.hash).toBe("#connection=google-drive&recovery=" + drive);
  expect(screen.queryByText(/Resume queued/)).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Resume this request" }));
  expect(await screen.findByText(/Resume queued/)).toBeVisible();
  expect(scopedRequests).toEqual([
    { op: "connections", connection: "google-drive", recovery: drive },
    { op: "resume_connection", connection: "google-drive", recovery: drive },
  ]);
});

it("keeps a scoped Drive metadata reconnect separate from file-content access", async () => {
  const metadata = "00000000-0000-4000-8000-000000000001";
  const content = "2c447ed2-2b41-4a20-b7f0-dcbc8ea738e7";
  const following = (fragment: string) => history.replaceState(null, "", "/personal/#" + fragment);
  const connectRequests: object[] = [];
  const fetch = vi.fn(async (_url: string, request: RequestInit) => {
    const payload = JSON.parse(String(request.body));
    const { op, recovery } = payload;
    if (op === "list") return Response.json({ errands: [], preferences: [], line: "+16045550100" });
    if (op === "connections") return Response.json({ connections: [{
      name: "google-drive", configured: true, connected: true, contentAccess: recovery === metadata,
      accountEmail: recovery ? "work@example.test" : "home@example.test",
      metadataRecovery: recovery === metadata, contentRecovery: recovery === content,
    }] });
    if (op === "connect") {
      connectRequests.push(payload);
      return Response.json({});
    }
    if (op === "capabilities") return Response.json({ models: [] });
    if (op === "instagram_status") return Response.json({ configured: false, connected: false, drafts: [] });
    throw new Error(`Unexpected op ${op}`);
  });
  vi.stubGlobal("fetch", fetch);
  following("connection=google-drive&recovery=" + metadata);
  render(<App />);
  const row = async () => within((await screen.findByText("Google Drive")).closest(".row") as HTMLElement);
  const scoped = await row();
  expect(scoped.getByText(/work@example\.test/)).toBeVisible();
  expect(scoped.getByText(/This saved request needs only file names and metadata/)).toBeVisible();
  expect(scoped.queryByRole("button", { name: /file contents|Switch to metadata|Disconnect|Check Google Drive access/ })).not.toBeInTheDocument();
  fireEvent.click(scoped.getByRole("button", { name: "Reconnect" }));
  await waitFor(() => expect(connectRequests).toEqual([{ op: "connect", connection: "google-drive", recovery: metadata }]));

  following("connection=google-drive&recovery=" + content);
  fireEvent(window, new HashChangeEvent("hashchange"));
  const withContent = await row();
  fireEvent.click(withContent.getByRole("button", { name: "Allow read-only file contents" }));
  await waitFor(() => expect(connectRequests.at(-1)).toEqual({
    op: "connect", connection: "google-drive", recovery: content, enable_drive_content: true,
  }));

  following("settings");
  fireEvent(window, new HashChangeEvent("hashchange"));
  const global = await row();
  expect(global.getByText(/home@example\.test/)).toBeVisible();
  expect(global.getByRole("button", { name: "Allow read-only file contents" })).toBeVisible();
  expect(global.getByRole("button", { name: "Disconnect" })).toBeVisible();
});
