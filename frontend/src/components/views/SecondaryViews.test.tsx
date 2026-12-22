import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { api } from "../../lib/api";
import { useAppStore } from "../../store/appStore";
import { KnowledgeView } from "./KnowledgeView";
import { SettingsDialog } from "./SettingsDialog";
import { SchedulesInboxView, plainExcerpt } from "./SchedulesInboxView";

const initial = useAppStore.getState();
beforeEach(() => {
  useAppStore.setState({ notifications: [], workInbox: { attention: [], recent: [] }, pushToast: vi.fn() });
  vi.spyOn(api, "getSchedules").mockResolvedValue({ jobs: [] });
  vi.spyOn(api, "listTriggers").mockResolvedValue({ ok: true, items: [] });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); useAppStore.setState(initial, true); });
const openMenu = (name: string) => fireEvent.pointerDown(screen.getByRole("button", { name }), { button: 0, ctrlKey: false });

it("shows plain notification excerpts and readable scheduled-run labels", async () => {
  useAppStore.setState({ notifications: [{ id: "n", kind: "schedule_run", title: "Briefing", body: "## Today\n**Done**: [report](https://example.com) and `notes`", status: "failed", created_at: 1 }] });
  useAppStore.setState({ workInbox: { attention: [{ id: "a", session: "s", title: "**Review**", kind: "approval", detail: "## Check\n[report](url) and _notes_" }], recent: [{ title: "**Report ready**", delivery: "completed" }] } });
  render(<SchedulesInboxView onClose={() => {}} />);
  expect(screen.getByText("Scheduled run")).toBeTruthy();
  for (const text of ["Review", "Check report and notes", "Report ready", "Failed", "Completed"]) expect(screen.getByText(text)).toBeTruthy();
  expect(plainExcerpt("```js\nconst x = 1\n```\n**Editorial _knowledge_ (`instagram-editorial`)…**")).toBe("const x = 1 Editorial knowledge (instagram-editorial)…");
  expect(screen.getByText("Today Done: report and notes")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Mark read" })).toBeNull();
  openMenu("Options for Briefing");
  expect(screen.getByRole("menuitem", { name: "Mark read" })).toBeTruthy();
  await waitFor(() => expect(api.getSchedules).toHaveBeenCalled());
});

it("requires schedule deletion confirmation and sends the current revision", async () => {
  vi.mocked(api.getSchedules).mockResolvedValue({ jobs: [{ id: "job", revision: 7, name: "Daily report", instruction: "Write report", active: true, next_run: "2026-12-09T09:00:00Z" }] });
  const mutate = vi.spyOn(api, "mutateSchedule").mockResolvedValue({});
  render(<SchedulesInboxView onClose={() => {}} />);
  fireEvent.click(screen.getByRole("button", { name: /Schedules/ }));
  await screen.findByText("Daily report");
  openMenu("Options for Daily report");
  fireEvent.click(screen.getByRole("menuitem", { name: "Delete schedule" }));
  expect(mutate).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(mutate).toHaveBeenCalledWith("POST", { op: "delete", id: "job", expected_revision: 7 }));
});

it("protects knowledge base deletion behind overflow and confirmation", async () => {
  vi.spyOn(api, "getContinuityMemory").mockResolvedValue({ ok: true, global_memory: "", session_memory: "", archives: [] });
  vi.spyOn(api, "getKnowledgeBases").mockResolvedValue({ items: [{ id: "runbooks", sources: [] }] });
  const mutate = vi.spyOn(api, "mutateKnowledgeBase").mockResolvedValue({});
  render(<KnowledgeView onClose={() => {}} />);
  fireEvent.click(screen.getByRole("button", { name: /Knowledge Bases/ }));
  await screen.findByText("runbooks");
  expect(screen.getByRole("button", { name: "Add text/markdown document" })).toBeTruthy();
  openMenu("Options for runbooks");
  fireEvent.click(screen.getByRole("menuitem", { name: "Delete knowledge base" }));
  expect(mutate).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  expect(mutate).not.toHaveBeenCalled();
  openMenu("Options for runbooks");
  fireEvent.click(screen.getByRole("menuitem", { name: "Delete knowledge base" }));
  fireEvent.click(screen.getByRole("button", { name: "Delete" }));
  await waitFor(() => expect(mutate).toHaveBeenCalledWith("/api/knowledge-bases/runbooks", "DELETE"));
});

it("opens pairing recovery on the integrations tab", async () => {
  vi.mocked(api.getSchedules).mockResolvedValue({ jobs: [{ id: "gmail", revision: 1, name: "Briefing", active: true, last_run: { state: "completed", reason: "This schedule’s Gmail pairing changed." } }] });
  const view = render(<SchedulesInboxView onClose={() => {}} />);
  fireEvent.click(screen.getByRole("button", { name: /Schedules/ }));
  fireEvent.click(await screen.findByRole("button", { name: "Review pairing" }));
  expect(useAppStore.getState().activeView).toBe("settings");
  expect(screen.getByText(/Schedule remains active/)).toBeTruthy();
  view.unmount();
  render(<SettingsDialog onClose={() => {}} />);
  expect(screen.getByRole("tabpanel", { name: "MCP & integrations" })).toBeTruthy();
});

it("lists Event Reflexes in the Schedules tab with pause and delete actions", async () => {
  vi.mocked(api.listTriggers).mockResolvedValue({
    ok: true,
    items: [{ id: "trig-1", name: "Workspace Health · Degraded", kind: "app_alert", target: "app-1", instruction: "Inspect", origin_session: "s1", cooldown_secs: 300, enabled: true, fire_count: 2, created_at: 1, reflex: { block_id: "health", action_id: "check", cadence_secs: 300, condition_state: "clear", consecutive_failures: 0, notify: ["inbox"] } }],
  });
  const toggleSpy = vi.spyOn(api, "toggleTrigger").mockResolvedValue({ ok: true, id: "trig-1", enabled: false });
  render(<SchedulesInboxView onClose={() => {}} />);
  fireEvent.click(screen.getByRole("button", { name: /Schedules/ }));
  await screen.findByText("Workspace Health · Degraded");
  expect(screen.getByText("Watching")).toBeTruthy();
  openMenu("Options for Workspace Health · Degraded");
  fireEvent.click(screen.getByRole("menuitem", { name: "Pause reflex" }));
  await waitFor(() => expect(toggleSpy).toHaveBeenCalledWith("trig-1", false));
});
