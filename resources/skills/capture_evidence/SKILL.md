---
name: capture_evidence
description: Capture redirect or browsing proof for abuse reports on /machine — HTTP headers, screenshots, optional MP4. Use instead of bash ffmpeg/playwright sidecars.
triggers:
  - record the screen
  - screen recording
  - redirect proof
  - abuse report
  - capture redirect
  - proof video
  - bareandfair.org
allowed-tools: browser web_fetch shell view_image
---

# capture_evidence

For redirect or browsing proof, use `web_fetch` or shell HTTP headers to record the redirect chain. Open the original URL with `browser(action="tab", tab_op="open", url=...)`, then use `browser(action="observe", screenshot=true)` to capture the page and final URL. Save the resulting screenshot artifact and report the observed destination. Capture a before screenshot when the original page remains visible before redirecting.

If video is requested, use an available supported recording capability and verify the resulting file before claiming it was captured. If none is available, report that limitation and provide the headers and screenshots instead.
