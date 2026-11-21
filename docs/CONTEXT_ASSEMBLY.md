# WebUI context assembly

Set `KAGEHA_CONTEXT_ASSEMBLY` on the WebUI backend and restart it to apply the setting.

- `direct` sends standalone arithmetic and common unit conversions in new, plain chats with Search Auto to the selected model with a short tool-free prompt. The model provides the answer in the normal streamed turn.
- `stable` also gives explicitly requested web research a compact search tool set. Successful capability discovery can add specific schemas from the authorized catalog. Older assistant prose can be retrieved from the current chat, and public page reads default to 2,400 characters with an option to request up to 8,000.
- `0` or an unset flag uses the default context assembly.

Stable assembly puts the working instructions before the conversation on fresh turns. Tool definitions keep their deterministic order. Gemini and OpenAI-compatible endpoints use the provider's implicit prefix cache. The application does not create cache objects or pad short requests.

Stats reports cached and fresh input from provider usage. Fresh input is calculated per call with both counts present and includes cache writes when the provider bills them separately. Older turns may have no fresh-input data. A partial value covers only the calls with enough data. Benchmark mode (`KAGEHA_BENCHMARK_TIMING=1`) records serialized section sizes and timing without recording prompt text.
