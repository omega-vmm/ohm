# Contributing

1. For a new chip, IP block or feature, open an issue first.
2. Keep one change to a pull request.
3. Run `make test`; for each chip it touches, `cargo ohm build` and
   `cargo ohm preview`; and `make e2e` if it touches chips behind
   switches. `make check` runs all of it.
4. Answer review by amending and force-pushing, so every commit passes.

To add a chip, run `cargo ohm new examples/<chip>` and give it a Device
ID in its `ohm.toml` (and in the ID table of any driver it uses).

## Commits

```
ohm dev: reload the driver when its module changes

Editing a comment rebuilt the same module and reloaded it for nothing.

Fixes #12
```

The subject is `<component>: <what changes>`, lower case, under 72
characters; the component is its directory, or the command. The body
says why, wrapped at 72.
