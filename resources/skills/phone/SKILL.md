---
name: phone
description: Handle requests involving real phone calls and the configured Kageha Personal carrier, including explicit vendor-call approval and delivery status.
---

# Phone calls

- Check the configured channel before promising a call. Use the owner-only Personal carrier setup for inbound calls and approved vendor calls. The WebUI Phone channel uses a configured gateway. See `integrations/personal/README.md` and `docs/CHANNELS.md` for setup.
- For a vendor call, confirm the exact international number and purpose, then prepare the script using the available carrier workflow. Wait for the owner’s approval tied to that exact proposal before dialing. Keep any denial or uncertain delivery attached to the original attempt.
- Report the carrier result and any spoken answer. Keep a spoken response short. Use the paired channel for a link or detailed follow-up when the user requests it.
