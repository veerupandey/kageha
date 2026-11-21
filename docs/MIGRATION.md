# Import legacy Kageha data

The Rust launcher can import data from an earlier Kageha installation. Use a
copy of the source data and a dedicated destination state directory. Stop
writes to the source before taking the copy.

From an extracted Kageha release, run one import per legacy domain.

```sh
./bin/kageha migrate --legacy-sessions /path/to/copied/sessions --state-dir /path/to/rust-state
```

| Flag | Data imported |
| --- | --- |
| `--legacy-sessions` | Conversation history and retained attachments |
| `--legacy-agents` | Saved agent definitions |
| `--legacy-task-plans` | Task plans |
| `--legacy-agent-knowledge` | Agent knowledge sources |
| `--legacy-projects` | Project definitions |
| `--legacy-workspace-knowledge` | Workspace knowledge sources. Also supply `--workspace /path/to/workspace`. |

Use the same `--state-dir` when opening the destination instance. Inspect the
imported chats, files, or settings before switching to it. Session imports
can resume against the same source copy. Retain that copy and resolve any
conflict reported by the importer before retrying.

Run conversation imports while the destination workspace is stopped. For
chats previously imported during a cutover, the command can adopt the saved
chat when its transcript and attachment checksums match the source exactly.
