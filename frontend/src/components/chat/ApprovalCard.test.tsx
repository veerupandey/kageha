import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { ApprovalCard } from "./ApprovalCard";
import { useAppStore } from "../../store/appStore";

const approval = { approval_id: "ap-1", action: "gmail_send", detail: "Send invoice email to alice@example.com" };

describe("ApprovalCard", () => {
  it("approves once and keeps thread scope in a secondary disclosure", async () => {
    const decide = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({ decideApproval: decide });
    render(<ApprovalCard approval={approval} />);
    expect(screen.getByText("Gmail send")).toBeTruthy();
    expect(screen.getByTitle("gmail_send")).toBeTruthy();
    const scope = screen.getByText("Approval scope").parentElement as HTMLDetailsElement;
    expect(scope.open).toBe(false);
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Approve once" })); });
    expect(decide).toHaveBeenCalledWith("ap-1", true, "once", undefined);
    scope.open = true;
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Allow for thread" })); });
    expect(decide).toHaveBeenLastCalledWith("ap-1", true, "session", undefined);
  });

  it("hides thread scope for specialist-risk approvals", () => {
    useAppStore.setState({ decideApproval: vi.fn() });
    render(<ApprovalCard approval={{ ...approval, risk_class: "specialist" }} />);
    expect(screen.queryByText("Approval scope")).toBeNull();
    expect(screen.queryByText("Allow for thread")).toBeNull();
    expect(screen.getByRole("button", { name: "Approve once" })).toBeTruthy();
  });

  it("supports a denial note and keyboard submission", async () => {
    const decide = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({ decideApproval: decide });
    render(<ApprovalCard approval={approval} />);
    fireEvent.click(screen.getByRole("button", { name: "Deny" }));
    expect(decide).not.toHaveBeenCalled();
    const reason = screen.getByRole("textbox", { name: "Reason for denying" });
    fireEvent.change(reason, { target: { value: " Save a draft instead " } });
    await act(async () => { fireEvent.keyDown(reason, { key: "Enter" }); });
    expect(decide).toHaveBeenCalledWith("ap-1", false, "once", "Save a draft instead");
  });

  it("cancels a denial with Escape and reports decision failures", async () => {
    const decide = vi.fn().mockRejectedValue(new Error("Connection lost"));
    useAppStore.setState({ decideApproval: decide });
    render(<ApprovalCard approval={approval} />);
    fireEvent.click(screen.getByRole("button", { name: "Deny" }));
    fireEvent.keyDown(screen.getByRole("textbox", { name: "Reason for denying" }), { key: "Escape" });
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(decide).not.toHaveBeenCalled();
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Approve once" })); });
    expect(screen.getByRole("alert").textContent).toBe("Connection lost");
  });
});
