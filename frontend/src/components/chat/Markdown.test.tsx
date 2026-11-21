import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { Markdown } from "./Markdown";

it("rewrites session file links and opens the decoded path in the inspector on plain clicks", () => {
  const onOpenFile = vi.fn();
  render(<Markdown
    sessionId="session/one"
    onOpenFile={onOpenFile}
    text="[**Report**](./artifacts/report%20one.pdf) and [Log](workspace/outputs/run.txt)"
  />);
  const report = screen.getByRole("link", { name: "Report" });
  const log = screen.getByRole("link", { name: "Log" });
  expect(report.getAttribute("href")).toBe("/api/sessions/session%2Fone/files/artifacts/report%20one.pdf");
  expect(log.getAttribute("href")).toBe("/api/sessions/session%2Fone/files/workspace/outputs/run.txt");
  expect(report.getAttribute("data-session-file")).toBe("artifacts/report one.pdf");
  expect(log.getAttribute("data-session-file")).toBe("workspace/outputs/run.txt");
  const icon = report.querySelector("svg[aria-hidden='true']");
  expect(icon).toBeTruthy();
  expect(icon?.getAttribute("width")).toBe("11");
  expect(icon?.getAttribute("height")).toBe("11");
  expect(report.textContent).toContain("Report");
  expect(fireEvent.click(report.querySelector("strong")!)).toBe(false);
  expect(fireEvent.click(log)).toBe(false);
  expect(onOpenFile.mock.calls).toEqual([["artifacts/report one.pdf"], ["workspace/outputs/run.txt"]]);

  for (const modifier of ["metaKey", "ctrlKey", "shiftKey", "altKey"]) {
    const allowedNavigation = vi.fn((event: MouseEvent) => {
      expect(event.defaultPrevented).toBe(false);
      event.preventDefault();
    });
    document.addEventListener("click", allowedNavigation, { once: true });
    fireEvent.click(report, { [modifier]: true });
    expect(allowedNavigation).toHaveBeenCalledOnce();
  }
  expect(onOpenFile).toHaveBeenCalledTimes(2);
});

it("preserves external, application, fragment, and unsafe relative links", () => {
  render(<Markdown sessionId="s1" text={[
    "[Website](https://example.com/file)", "[Thread](/t/s2)", "[API](/api/example)",
    "[Fragment](#chapter)", "[Email](mailto:example@example.com)", "[Phone](tel:1234)",
    "[Parent](artifacts/%2e%2e/secret.txt)",
  ].join(" ")} />);
  expect(screen.getAllByRole("link").map((link) => link.getAttribute("href"))).toEqual([
    "https://example.com/file", "/t/s2", "/api/example", "#chapter",
    "mailto:example@example.com", "tel:1234", "artifacts/%2e%2e/secret.txt",
  ]);
});

it("places Markdown tables in a horizontal scroll wrapper", () => {
  render(<Markdown text={"| Resolution | Renderer |\n| --- | --- |\n| 1080p | Playwright |"} />);
  expect(screen.getByRole("table").parentElement?.classList.contains("overflow-x-auto")).toBe(true);
  expect(screen.getByRole("columnheader", { name: "Resolution" })).toBeTruthy();
  expect(screen.getByRole("cell", { name: "Playwright" })).toBeTruthy();
});
