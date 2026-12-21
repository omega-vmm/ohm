# Contributing

1. Open an issue before starting a new device, IP block or feature.
2. Keep each pull request to one change.
3. Run `make test`. For each example you touch, also run
   `cargo ohm -C examples/<chip> check` and `cargo ohm -C examples/<chip> e2e`.
   Run `make e2e` if you touch devices behind switches. `make check` runs
   all of it.
4. Answer review by amending and force-pushing, so that every commit
   passes.

To add an example, run `cargo ohm new examples/<chip>`, then give it a
Device ID in its `ohm.toml`, and in the ID table of any driver that binds
it.

## Commits

```
ohm dev: reload the driver when its module changes

Editing a comment rebuilt the same module and reloaded it for nothing.

Fixes #12
```

The subject is `<component>: <what changes>`, in lower case and under 72
characters. The component is a directory or a command. The body says why,
wrapped at 72 characters.
