# Contributing

```sh
make test    # every unit, simulator and conformance test, and every example's; no VM
make lint    # rustfmt, Clippy, and `ohm check` on every example
make e2e     # SR-IOV, hot-plug, AER and P2P of chips behind switches
make check   # all of the above, plus synthesis and a guest for every example
```

`cargo ohm` runs the `ohm` of this checkout. omega-vmm is built at the
commit that `Cargo.lock` pins. To work on both at once, set
`OMEGA_VMM=../omega-vmm` and patch its crates in with
`[patch."https://github.com/omega-vmm/omega-vmm"]`. Guests need the packages
in [`apt-requirements.txt`](apt-requirements.txt) to build drivers and
images.

## Pull requests

1. Open an issue before starting a new chip, IP block or feature.
2. Keep each pull request to one change.
3. Run `make test`. For each example you touch, also run
   `cargo ohm -C examples/<chip> check` and `cargo ohm -C examples/<chip> e2e`.
   Run `make e2e` if you touch chips behind switches. `make check` runs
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
