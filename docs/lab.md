# The lab

The lab is the Linux guest that `ohm up` boots with the chip in a PCIe slot.
It is an Ubuntu machine and a one-node Kubernetes cluster,
[k3s](https://k3s.io). It runs until `ohm down`, and its disks stay in
`target/lab/` until `ohm lab reset`.

```sh
ohm up                        # in one terminal; q leaves the lab running
ohm exec lspci                # in another: a command in the lab, as root
ohm kubectl get pods
ohm logs                      # the console
ohm down
```

A chip with several links has a guest on each, as a DPU has its own OS beside
its host's. `host`, on link 0, is the one with Kubernetes; `ohm exec --guest
LINK` runs a command on another.

On macOS the guests are arm64, and Docker builds the chip's driver. There are
no taps: a chip's Ethernet port connects to a simulated host, which answers
pings and echoes UDP and TCP.

## Resources

Each part of the chip is a resource. `ohm up` builds it, makes it live in the
lab, and updates it as you edit. A build that fails leaves the last good one
live, and `ohm logs RESOURCE` shows its errors.

| Resource | Made from | An update |
| --- | --- | --- |
| `hw` | The chip's RTL, Rust and registers | Swaps the chip in its slot |
| `guest` | `guest/`, and `[guest] dirs` | Replaces the files in the guest |
| `device-plugin` | `[device-plugin]` | Upgrades ohm's device plugin |
| `driver` | `driver/` | Loads the module in place of the last |
| `image.NAME` | `Dockerfile`, or `[image.NAME]` | Pushes the image and restarts its pods |
| `chart` | `chart/` | Upgrades the Helm release, named for the chip |

Keys 1–9 in `ohm up` update a resource now. `trigger = "manual"` in a
resource's table makes that the only time it updates, for a slow build:

```toml
[hw]
trigger = "manual"
```

### Files in the guest

The files of `guest/` are on the guest's `PATH`. `[guest]` adds directories of
data, under `/opt/ohm/chip/`:

```toml
[guest]
dirs = ["sw/"]                   # /opt/ohm/chip/sw/
```

### Packages in the guest

A guest has no network. For what a guest needs beside the chip's own files, as
a vendor's driver, `[lab]` names a script that installs it, and a list of the
downloads it installs from:

```toml
[lab]
setup = "lab/setup"              # runs as root, in the downloads' directory
files = "lab/debs.lock"          # lines of a SHA-256 and a URL
```

```sh
#!/bin/sh
set -e
dpkg --install ./*.deb
```

A line of the list can end with a name for the file. It needs one if the URL's
is over 64 characters, as a Python wheel's often is.

What only some labs need goes in a `[lab.with.NAME]`, which has a `setup` and
`files` of its own. A lab has those that `OHM_LAB_WITH` names, separated by
commas. They run in order of name, after `[lab]`'s own, each on a copy of the
disk of the one before:

```toml
[lab.with.torch]                 # OHM_LAB_WITH=torch ohm up
setup = "lab/wheels"
files = "lab/torch.lock"
```

ohm runs each script in a guest of its own, without the chip, and keeps the
disk in its cache: every lab since starts from a copy. It makes another
when the script or the list changes. A lab that has a disk keeps it, so run
`ohm lab reset` to have the new one.

### Images

ohm builds each image with Docker on your machine and pushes it to a registry
there, from which the guest pulls it as `ohm.local/NAME`. The guest reaches
the registry over vsock, so it needs no network and you need no root.

`inputs` names the files an image is built from. `live` copies changes to some
of them into the running containers instead of building:

```toml
[image.mychip]
inputs = ["Dockerfile", "python/", "driver/mychip.h"]
live = { sync = { "python/" = "/opt/mychip/" }, run = "kill -HUP 1" }
```

### The device plugin

The device plugin offers the chip's device nodes to Kubernetes, so that a pod
asks for the chip as it would for a GPU:

```toml
[device-plugin]                  # each /dev/mychipN is one mychip.dev/engine
resource = "mychip.dev/engine"
devices = "/dev/mychip[0-9]*"
```

When the chip or its driver is swapped, ohm deletes the pods that hold a
device, and their controllers start them again once it is back.

## Checks

A check is a command that passes if it exits 0. `ohm test` runs the chip's
simulator tests, then its checks in the lab, which it leaves running. `ohm ci`
does the same in a fresh lab, and powers it off after. `ohm up` runs a check
again when a resource it comes `after` updates; without `after`, that is any
resource.

```toml
[check.e2e]                      # in the lab
run = "mychip-e2e --size {QSIZE}"

[check.serve]                    # in the lab, once the chart is live
after = ["chart"]
run = "helm test mychip --logs"
```

A check in the lab runs as root, with the files of `guest/`, `kubectl` and
`helm` on its `PATH`, and the `ohm-guest` and `e2e-guest` that the examples'
checks run. `{QSIZE}` is the value of a
[parameter](chip.md#parameters).

A check that fails leaves its output, the console, and the logs of the pods
and the kernel in `target/test/NAME/`.

### From the host

A check with `host = true` runs on your machine. It reaches the lab through
`[lab] forward`, which joins ports of the host's to a Service, a pod or a port
of the lab's:

```toml
[check.http]
host = true
run = "curl --fail http://127.0.0.1:8080/healthz"

[lab]
forward = ["8080=svc/mychip:80"]
```

`ohm forward 9000=pod/mychip-0:9000` joins one by hand.

### Across links

`links` are commands that run beside the check, on the guests of other links.
The check starts once each has printed `step ready`. Each is then sent `done`,
and must pass too:

```toml
[check.e2e]
run = "mychip-e2e host"
links = { mgmt = "mychip-e2e mgmt" }
```
