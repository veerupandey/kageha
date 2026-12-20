import { describe, expect, it, vi, beforeEach } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { DesktopOverlayStage } from "./DesktopOverlayStage";
import { api } from "../../lib/api";

vi.mock("../../lib/api", () => ({
  api: { getOverlay: vi.fn(), clearOverlay: vi.fn() },
}));

describe("DesktopOverlayStage", () => {
  beforeEach(() => vi.clearAllMocks());

  it("mounts the shared overlay stage click-through for scenes, interactive for widgets, and clears on click", async () => {
    vi.mocked(api.getOverlay).mockResolvedValue({
      revision: 3, width: 1440, height: 900, dismiss_pill: true,
      shapes: [
        { id: "r1", shape: "reticle", x: 300, y: 200, style: "scifi" },
        { id: "ar1", shape: "html", presentation: "scene", fit_window: true, window_id: 99, html: "<canvas></canvas>" },
      ],
      live_caption: { role: "assistant", state: "speaking", text: "Scanning target" },
    });
    vi.mocked(api.clearOverlay).mockResolvedValue({ ok: true });

    const { rerender } = render(<DesktopOverlayStage sessionId="chat-linux-1" />);
    await waitFor(() => expect(screen.getByTestId("desktop-overlay-stage")).toBeTruthy());
    const iframe = screen.getByTitle("Desktop HUD overlay");
    expect(iframe.getAttribute("src")).toBe("/api/overlay/stage");
    expect(iframe.className).toContain("pointer-events-none");

    fireEvent.click(screen.getByRole("button", { name: "Clear HUD overlay" }));
    await waitFor(() => expect(api.clearOverlay).toHaveBeenCalledWith("chat-linux-1"));
    await waitFor(() => expect(screen.queryByTestId("desktop-overlay-stage")).toBeNull());

    vi.mocked(api.getOverlay).mockResolvedValue({
      revision: 4, width: 1440, height: 900, dismiss_pill: true,
      shapes: [{ id: "w1", shape: "widget", title: "Telemetry", html: "<p>OK</p>" }],
      live_caption: null,
    });
    rerender(<DesktopOverlayStage sessionId="chat-linux-2" />);
    await waitFor(() => expect(screen.getByTitle("Desktop HUD overlay").className).toContain("pointer-events-auto"));
  });
});
