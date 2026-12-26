# Kubernetes: Claude instructions

The controller of Limentin for the Kubernetes Gateway API: one Rust workspace, one program, one image together with the engine.

## Commands

```bash
cargo test -p limentin-kube-translate name   # while you work: the narrowest test
./check.sh                                   # once, before you push: CI runs the same
test/cluster.sh                              # a cluster on this machine with everything installed
test/conformance.sh [test]                   # the official tests, all or one
test/conformance.sh models [test]            # the same for InferencePool
```

`check.sh` needs the program of the engine: `../engine/target/*/limentin`, or its path in `LIMENTIN`.

## How it works

`watch` keeps a copy of all objects that matter. After a change, `translate` makes everything anew from this `World`: a config for each gateway and a status for each object. `agents` offers the config to the agents, which ask over HTTPS with the token of their service account (`serve`). An agent checks the config with the real program, writes it and asks the gateway to load it. What it reports ends up in the next `World` and in the statuses. Only the copy that leads (`leader`) writes to the cluster (`apply`), and only it has the label that the service of the controller selects.

## Rules

- The code rules of the engine count here too, with the same lints.
- **Decisions belong in `translate`,** which has no I/O. The controller and the agent only carry things.
- **One wrong object must never break the gateway for others.** Whatever the engine would refuse has to be found in `translate`, and told in a status. Every config in a test goes through `limentin check`.
- **Text from an object never goes into a condition or a template by itself.** `text.rs` quotes it.
- **Unknown fields and words are no error** when an object is read: a newer Gateway API must not blind us. So the types in `api` are our own.
- **A reference into another namespace** needs a `ReferenceGrant`: ask `World::permits`.
- The chart's `files/crds.yaml` is made by `limentin-kubernetes crds`. `check.sh` compares.
- The rights in `chart/templates/rights.yaml` are the only ones it has. Add one there when the code needs it.
