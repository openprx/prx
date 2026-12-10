# `prx xin` command line

`prx xin` manages Xin tasks and goals from the shell. It works on the same
store (`{workspace}/xin/tasks.db`) and calls the same store functions as the
`xin` tool, so a goal made here is run by the daemon or by `prx chat` like any
other. Work created from the CLI is the operator's own: it has no owner,
origin `LocalOperator` and `created_via = operator_cli`. Every command acts at
once; there is no confirmation prompt and no `--force` flag.

Errors go to stderr with exit code 1. A graph error starts with its code:
`xin_step_dependency_unknown`, `xin_step_dependency_self`,
`xin_step_dependency_cycle`, `xin_step_key_duplicate`, `xin_step_key_invalid`.
A rejected goal or step writes nothing.

## Tasks

```
prx xin add <name> <payload> [--description T] [--execution-mode agent_session|shell]
    [--priority low|normal|high|critical] [--recurring --interval-secs N]
    [--context task|fresh] [--deliver note|message|none]
```

A recurring task needs `--interval-secs` of at least 1 (0 means "no
interval"); there is no larger floor. The other task commands (`status`,
`list`, `get`, `update`, `remove`, `pause`, `resume`, `cancel`, `run`, `runs`,
`events`) are unchanged.

## Goals

| Command | Effect |
|---|---|
| `prx xin goals add <name> [--description T] [--priority P] [--deliver note\|message\|none] [--steps JSON \| --steps-file PATH] [--json]` | Create a goal, with all its steps when given. |
| `prx xin goals list [--json]` | One row per goal. |
| `prx xin goals get <id> [--json]` | The goal and its steps. |
| `prx xin goals steps <id> [--json]` | The steps of a goal (same as `steps list`). |
| `prx xin goals runs <id> [--json]` | Every attempt of every step of the goal. |
| `prx xin goals run <id> [--json]` | Clear the retry wait of every pending step. |
| `prx xin goals pause\|resume\|cancel\|remove <id>` | Goal lifecycle. |

`--steps` takes a JSON array. Each item has `name` and `payload`, and
optionally `key`, `depends_on` (a list of keys), `description`,
`execution_mode` (`agent_session` or `shell`), `max_attempts` (at least 1),
`retry_backoff_secs`, `provider`, `model` and `lease_ttl_secs`. These are the
fields of the `xin` tool's `steps`; an unknown field is an error. The store
validates keys, dependencies and cycles, and its error is printed unchanged.

```
prx xin goals add release --steps '[
  {"key":"a","name":"fetch a","payload":"curl -sf $A -o a","execution_mode":"shell","depends_on":[]},
  {"key":"b","name":"fetch b","payload":"curl -sf $B -o b","execution_mode":"shell","depends_on":[]},
  {"key":"c","name":"merge","payload":"cat a b > out","execution_mode":"shell","depends_on":["a","b"]}
]'
```

## Steps

| Command | Effect |
|---|---|
| `prx xin steps add <goal-id> <name> <payload> [flags] [--json]` | Append a step. |
| `prx xin steps list <goal-id> [--json]` | Position, key, status, dependencies, attempts, next attempt time. |
| `prx xin steps get <id> [--json]` | One step. |
| `prx xin steps retry <id> [--json]` | Reset the step and its completed or running dependents to pending. |
| `prx xin steps skip <id> [--json]` | Mark the step satisfied for its dependents. |
| `prx xin steps remove <id> [--json]` | Remove the step; its dependents join its own dependencies. |
| `prx xin steps runs <id> [--json]` | The attempts of one step. |

`steps add` flags: `--description`, `--execution-mode`, `--lease-ttl-secs`,
`--key`, `--depends-on k1,k2` (comma separated or repeated), `--no-depends`,
`--max-attempts N`, `--retry-backoff-secs N`, `--provider P` and `--model M`.
Without `--depends-on` and `--no-depends` the step depends on the goal's
previous step. `--no-depends` means no dependency, so the step runs in
parallel with the others. Without `--max-attempts` a failing step is retried
without a ceiling after a growing wait.

The step table marks a step that waits on a terminally failed step as
`(blocked)` in its status column. `--json` prints the objects the `xin` tool
returns: `{"goal": ..., "steps": [...]}`, `{"steps": [...]}`, one step object,
or `{"runs": [...]}`; `steps retry` adds `reset` and `goals run` adds
`cleared`.
