# Rattle example apps

Experimental apps in Anthropic's Rattle language for the NexusAI OS sandbox.
What this is and is not: [Rattle apps](../../docs/development/rattle-apps.md).

| App | Shows | Try | Manifest |
|---|---|---|---|
| [`tally`](tally/src/main.rt) | arguments, exit status, panics, sleeping | `app run tally 3 4 5` | none |
| [`speed`](speed/src/main.rt) | how fast the sandbox computes on your board, with checked answers | `app run speed` | none |
| [`peak`](peak/src/main.rt) | a contract with a checked proof | `app run peak 3 41 7` | none |
| [`guess`](guess/src/main.rt) | reading the console | `app run --time 600 guess` | none |
| [`readings`](readings/src/main.rt) | reading a file you push, with a bar for each value | `app run readings` | `fs-read` |
| [`notes`](notes/src/main.rt) | keeping a file between runs | `app run notes add buy milk` | `fs-read,fs-write` |

`make rattle-examples` builds them all into `target/nxapps/`. How to put them on
an Orange Pi: [Run the examples on a board](../../docs/development/rattle-apps.md#run-the-examples-on-a-board).

`make rattle-prove APP=examples/rattleapps/peak` checks the proofs of an app's
source. Of these, only `peak` states a contract; for the others a passing check
means no undefined behaviour. What that covers:
[Check proofs](../../docs/development/rattle-apps.md#check-proofs).
