# Kageha Rust resources

The canonical bundled skills live in `skills/`. The model catalog is `models.yaml`.
These are data resources, separate from the Python package layout.

The Rust WebUI loads `creative-tool-catalog` from the configured resource root at
startup. Search for `creative-tool-catalog` in capability discovery to find its
[repository list](skills/creative-tool-catalog/references/repositories.md) and
on-demand setup guidance. Catalog updates apply on restart to an unmodified
bundled copy. Users can also import the skill directory through Skills settings.
Ask the default agent to add a tool and include its link. The same request works
in paired Kageha Personal chats, approved native messaging channels, and verified
Gmail commands. Kageha checks the upstream setup docs and saves the verified
public GitHub repository. Catalog reads include the saved additions.

Each backend uses its local state by default. To share additions between profiles
owned by the same person, place a `creative-catalog.path` file in each backend's
state directory with the absolute path to the same private (0700) directory.
Install the catalog skill in each profile whose resources do not bundle it.

An installed composition uses `bin/kageha` and `share/kageha/`, with the built
frontend under `share/kageha/webui/`. Explicit `--resources` or
`KAGEHA_RESOURCE_DIR` selects another resource root. Installed resource lookup
never searches a compiled source-checkout path.

Some retained skills still include Python helpers or Python-specific instructions.
They remain visible migration blockers until native replacements pass acceptance;
moving those files here does not establish Python-free skill parity. The legacy
source-tree links are temporary coordination aids and block the cutover gate.
