# Gemini 3.8 TTS in Kageha

Kageha defaults to `gemini-3.8-flash-lite-tts` for generated voiceovers and
spoken replies. Set `KAGEHA_VOICE_MODEL=gemini-3.8-flash-tts` when expression
and narration quality matter more than latency. Both use the Gemini
Interactions API and request headerless 24 kHz PCM so existing WAV writing,
phone transcoding, and playback paths keep working.

`KAGEHA_VOICE_NAME` accepts a prebuilt voice such as `Kore`, or a `voice_...`
ID created through Google's Voice Design or Voice Replication flow. Set
`KAGEHA_VOICE_STYLE` for a default delivery style; durable narration jobs can
also pass style per request. Kageha sends style as speech metadata so it is
not read aloud as part of the transcript.

Create or replicate a voice in Google AI Studio or the Gemini Voices API,
including Google's consent verification for replication, then configure the
returned ID. Live conversation remains on Gemini Live and its chosen voice;
this TTS model is for generated speech from text, not the duplex Live session.
