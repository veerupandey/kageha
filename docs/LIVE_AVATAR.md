# Live avatar and visual input

Kageha's Live voice mode remains audio-only by default. In the immersive voice
view, **Share camera** and **Share screen** send up to one 768 px JPEG frame per
second to the active Gemini Live session. Sharing starts only after the user
clicks a control and stops when the session ends. Frames are not journaled.

## Built-in avatar

Avatar output uses Gemini Enterprise Agent Platform rather than Kageha's
Gemini API key endpoint. Install the optional dependencies and configure Google
Cloud Application Default Credentials for a project with Gemini 3.8 Live access:

```bash
uv sync --extra live-avatar
gcloud auth application-default login
export KAGEHA_LIVE_AVATAR_PROJECT=your-project-id
export KAGEHA_LIVE_AVATAR_LOCATION=us-central1
export KAGEHA_LIVE_AVATAR_NAME=Ben
```

Start `kageha webui` from the same environment. When the project variable is
set, Live voice requests `VIDEO` with the built-in avatar and plays the MP4
stream in the immersive view. The browser must support Media Source Extensions
and the codec returned by Google. Remove `KAGEHA_LIVE_AVATAR_PROJECT` to return
to the existing audio-only mode. Custom avatars are not configured here;
Google requires allowlisting for those.

Delegated agent turns continue on Kageha's application loop if the voice
connection closes. The bridge records a detached event, and completion or
failure is written to the session event journal. The spoken result cannot be
delivered after the call; inspect the same thread for the finished turn.

## Using Live as the control surface

Ask Live to perform the same work you would type into the chat. Its
`consult_agent` call runs a turn in the active Kageha thread with the normal
tools, permissions, artifacts, and job support. The immersive view shows the
current tool or verification step and a short result preview. **View in
thread** opens the session and its artifact panel for files and longer output.

When a delegated turn requests approval, Live shows Kageha's existing
approval banner in the overlay. Review the action and approve or deny it
there; the voice model cannot grant permissions on its own. Questions and
credential prompts use their existing UI flows. Spoken commands are never
interpreted as an approval response.
