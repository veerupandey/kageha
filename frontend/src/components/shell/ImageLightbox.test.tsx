import { describe, expect, it, afterEach } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { ImageLightbox } from "./ImageLightbox";
import { useAppStore } from "../../store/appStore";

describe("ImageLightbox", () => {
  afterEach(() => {
    cleanup();
    useAppStore.getState().closeLightbox();
  });

  it("renders fullscreen image with open-in-new-tab and download links and closes on Escape", () => {
    useAppStore.getState().openLightbox({
      src: "/api/sessions/s1/files/artifacts/poster.png",
      alt: "Orbital Drift",
      downloadName: "poster.png",
    });

    render(<ImageLightbox />);
    expect(screen.getByRole("dialog", { name: "poster.png" })).toBeTruthy();
    const newTab = screen.getByRole("link", { name: /Open in new tab/i });
    expect(newTab.getAttribute("href")).toBe("/api/sessions/s1/files/artifacts/poster.png");
    expect(newTab.getAttribute("target")).toBe("_blank");

    fireEvent.keyDown(window, { key: "Escape" });
    expect(useAppStore.getState().lightboxImage).toBeNull();
  });

  it("renders inline SVG diagrams fullscreen with zoom controls", () => {
    useAppStore.getState().openLightbox({
      src: "data:image/svg+xml;charset=utf-8,%3Csvg%20viewBox%3D%220%200%20800%20200%22%3E%3C/svg%3E",
      svg: '<svg id="mmd-1-lb" viewBox="0 0 800 200"><text>Flow</text></svg>',
      alt: "Mermaid diagram",
      downloadName: "diagram.svg",
    });

    const { container } = render(<ImageLightbox />);
    const svg = container.querySelector("svg#mmd-1-lb") as SVGElement;
    expect(svg).toBeTruthy();
    expect(svg.style.width).toBe("100%");

    fireEvent.click(screen.getByRole("button", { name: "Zoom in" }));
    expect(svg.style.width).toBe("1000px");
    expect(svg.style.height).toBe("250px");

    fireEvent.click(screen.getByRole("button", { name: "Fit to screen" }));
    expect(svg.style.width).toBe("100%");
  });
});
