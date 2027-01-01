# Model switching: the pickers

The model chip's popup and the create-focus sheet list one row per model family (Haiku, Sonnet, Opus, Fable).
Choosing a family row asks for the alias, which the installed Claude CLI resolves to a version of its choosing.

## Newer versions

The CLI can list a version before the family alias points at it (for example Sonnet 5.6 while `sonnet` still
resolves to 5.5). The pickers offer each such version as an extra row under its family, marked "newer than the
default", so it can be used without waiting for the alias to move. Choosing it asks for the full model name. Once
the alias moves up to that version the extra row disappears and the family row resolves to it.

On the wire, `model_catalog` carries these rows in an optional `newer` list, shaped like `families`, where `alias`
and `resolved` are both the full name. It is left out when empty, and a client that doesn't know it ignores it.
A row qualifies when its name is `claude-<family>-<major>-<minor>` (optionally followed by a date) and its version
is strictly higher than the one the family alias resolves to (`ModelCatalog::newer_wire`, `src/model/catalog.rs`).

## A model chosen by an agent

`nostromo.create_focus` takes `model` and `effort` for the focus it creates (fields and replies:
[agent layout](mcp/agent-layout.md)). It cannot change the model of a focus that already exists, running or stopped.
The model must be one the CLI's model list has, and a per-agent default applies however the agent's name is written
(`perri`, `Perri`, `plugin:perri`).

An agent asking for a costlier model or a higher effort needs the user's approval. There is no approval prompt yet,
so such a request is refused. A choice is allowed when it is not an upgrade over either of:

- what the calling focus runs now (model and effort), or
- what the new focus would run anyway: the per-agent default, else the persona's declared `model:`.

Families rank haiku < sonnet < opus < fable, and an omitted effort counts as `medium`. Versions within a family are
not ranked, so an older pinned version that costs more per token than the alias is still allowed. A model of a family with no
known price (including a suffixed alias such as `sonnet[1m]`) only vouches for itself. With neither baseline known,
nothing is allowed. Setting `AGENT_UPGRADE_NEEDS_APPROVAL_IN_ALL_POSTURES` in `src/model/policy.rs` to `false`
removes the ceiling.
