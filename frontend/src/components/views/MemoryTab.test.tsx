import { describe, expect, it, vi, beforeEach } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { MemoryTab, MemoryTabActions, useContinuityMemory } from "./MemoryTab";
import { api } from "../../lib/api";

vi.mock("../../lib/api", () => ({
  api: {
    getContinuityMemory: vi.fn(),
    saveContinuityMemory: vi.fn(),
    consolidateContinuityMemory: vi.fn(),
  },
}));

function Harness({ chatId = "chat-1", title = "Job Search" }: { chatId?: string | null; title?: string | null }) {
  const memory = useContinuityMemory(chatId, true);
  return (
    <div>
      <MemoryTabActions memory={memory} />
      <MemoryTab memory={memory} activeSessionId={chatId} activeSessionTitle={title} />
    </div>
  );
}

describe("MemoryTab", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(api.getContinuityMemory).mockResolvedValue({
      ok: true,
      global_memory: "Target role: Senior AI Engineer",
      session_memory: "Reviewing offers",
      archives: ["context.archive.1000.jsonl"],
      max_bytes: 4096,
    });
    vi.mocked(api.saveContinuityMemory).mockImplementation(async ({ scope, content }) => ({
      ok: true,
      global_memory: scope === "global" ? content.trim() : "Target role: Senior AI Engineer",
      session_memory: scope === "session" ? content.trim() : "Reviewing offers",
      archives: ["context.archive.1000.jsonl"],
      max_bytes: 4096,
    }));
    vi.mocked(api.consolidateContinuityMemory).mockResolvedValue({
      ok: true,
      trigger: "manual",
      consolidated: [{ chat_id: "chat-1" }],
    });
  });

  it("loads global and thread memory, shows archive badge, and enables Save only when dirty", async () => {
    render(<Harness />);
    const globalBox = (await screen.findByLabelText("Global Memory")) as HTMLTextAreaElement;
    expect(globalBox.value).toBe("Target role: Senior AI Engineer");
    expect((screen.getByLabelText("This Thread") as HTMLTextAreaElement).value).toBe("Reviewing offers");
    expect(screen.getByText("1 archived snapshot")).toBeTruthy();

    const saveButtons = screen.getAllByRole("button", { name: "Save" }) as HTMLButtonElement[];
    expect(saveButtons[0].disabled).toBe(true);

    fireEvent.change(globalBox, { target: { value: "Target role: Staff AI Engineer" } });
    expect(saveButtons[0].disabled).toBe(false);
    fireEvent.click(saveButtons[0]);

    await waitFor(() => {
      expect(api.saveContinuityMemory).toHaveBeenCalledWith({
        scope: "global",
        chat_id: "chat-1",
        content: "Target role: Staff AI Engineer",
      });
    });
  });

  it("requires confirmation to clear and supports on-demand consolidation", async () => {
    render(<Harness />);
    await screen.findByLabelText("Global Memory");

    const clearButtons = screen.getAllByRole("button", { name: "Clear" });
    fireEvent.click(clearButtons[0]);
    fireEvent.click(screen.getByRole("button", { name: "Clear memory" }));

    await waitFor(() => {
      expect(api.saveContinuityMemory).toHaveBeenCalledWith({
        scope: "global",
        chat_id: "chat-1",
        content: "",
      });
    });

    fireEvent.click(screen.getByRole("button", { name: "Consolidate" }));
    await waitFor(() => {
      expect(api.consolidateContinuityMemory).toHaveBeenCalledWith("chat-1");
    });
  });
});
