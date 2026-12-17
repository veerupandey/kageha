import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import { useAppStore } from "../../store/appStore";
import { MeterChip } from "./MeterChip";

it("reports partial coverage without extrapolating a cache hit rate", () => {
  useAppStore.setState({ meterBySession: { audit: {
    modelCalls: 5, inputReports: 2, outputReports: 2, cacheReports: 2,
    inputTokens: 27159, outputTokens: 485, cachedTokens: 3456, updatedAt: 0,
  } } });
  render(<MeterChip sessionId="audit" />);
  fireEvent.click(screen.getByRole("button", { name: /Partial/ }));
  expect(screen.getByText(/27,159/)).toBeTruthy();
  expect(screen.getAllByText(/2 of 5 calls reported/)).toHaveLength(3);
  expect(screen.queryByText(/served from cache/)).toBeNull();
});

it("distinguishes zero reads from unavailable counts", () => {
  useAppStore.setState({ meterBySession: { local: { modelCalls: 1, updatedAt: 0 },
    full: { modelCalls: 1, updatedAt: 0, inputReports: 1, outputReports: 1, cacheReports: 1, inputTokens: 100, outputTokens: 0, cachedTokens: 0 } } });
  const { rerender } = render(<MeterChip sessionId="local" />);
  expect(screen.getByText(/Usage unknown/)).toBeTruthy();
  rerender(<MeterChip sessionId="full" />);
  fireEvent.click(screen.getByRole("button"));
  expect(screen.getByText("0%")).toBeTruthy();
});
