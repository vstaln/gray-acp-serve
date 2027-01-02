# gray-acp-serve (`gray-acp`)

Expose **gray** as an [ACP](https://agentclientprotocol.com) agent — the
inverse of `gray-acp-bridge` (which lets gray *drive* other ACP agents).
An ACP client (Zed, t3code, or another gray) spawns `gray-acp` and talks
newline-delimited JSON-RPC on stdio. Every session is one chat held by
`gray serve`, Gray's own long-running server, and its progress streams back
as `session/update` notifications.

## Wire surface

| Method | Behavior |
|---|---|
| `initialize` | `protocolVersion: 1`, `agentInfo`, honest capabilities (`loadSession: true`, pictures and attached files, no audio, MCP servers over http once the plugin is installed), `authMethods` with one terminal sign-in for clients that can open a terminal |
| `authenticate` | Acknowledged (`{}`) — signing in happens in a terminal, see below |
| `session/new` | `{cwd, mcpServers}` → `{sessionId}` (`acp-<uuid>`); `cwd` is the folder the chat works in; `mcpServers` are passed on, see below |
| `session/prompt` | `{sessionId, prompt:[blocks]}` → runs the turn, streams `agent_message_chunk` / `agent_thought_chunk` / `tool_call`+`tool_call_update`, replies `{stopReason, usage?}` |
| `session/cancel` | Notification → stops the running turn; the prompt replies `stopReason: "cancelled"` |
| `session/request_permission` | Sent when Gray or a plugin asks you something in the middle of a turn |
| `session/load` | Replays a saved chat and holds it again. Any Gray chat works, also one from the terminal or the desktop app |
| `session/resume` | The same without the replay |
| `session/list` | The 200 latest chats, of `cwd` when given |
| `session/close` | Stops a running turn and lets go of the chat |
| `session/set_config_option` | `model` and `effort`, offered by `session/new`, `load` and `resume`. As in Gray itself, a choice before the first message is also the default for new chats, and a later one is for that chat only |
| `available_commands_update` | `/context`, `/compact`, `/undo`, `/redo`, `/retry`, `/jobs`, `/reload` and the commands of your plugins |
| `session/fork`, `session/set_mode` | `-32601` — not advertised |

## Signing in

Gray keeps its keys and sign-ins itself, in `~/.gray`. While it has no model
yet, opening a chat answers `-32000` (sign-in required), and the client can
run `gray-acp --setup` in a terminal:

1. Pick a provider, or give the address of your own server.
2. Paste its key, which stays hidden, or finish its own sign-in.
3. Pick the model for new chats.

When Gray itself is missing, it first offers to run Gray's own installer.

Gray checks the key and saves it, the same way `/models` does. Run it again to
add another provider. Clients that cannot open a terminal say to run `gray`
in one instead.

## The editor's MCP servers

Gray can only get tools from a plugin, so this needs the plugin in Gray once:

```sh
gray plugin install acp-serve
```

`gray-acp` then writes the servers of a chat to a file only you can read and
names that file to the chat's Gray. Gray starts `gray-acp sidecar`, which
connects to the servers, over stdio or http, and offers their tools. The file
is deleted when the chat closes, and keys never reach the environment of the
commands Gray runs. A server that does not start is named in the chat.

Without the plugin, a chat says once what to run. Servers of the older `sse`
kind are not supported. A chat that is still open in another Gray window keeps
the servers it started with.

## How a turn runs

`session/new` opens a chat through `gray serve attach`, which starts the
server when it is not running. The chat's Gray stays up between messages, so a
message costs no new start, and several sessions run side by side. The server
ends a chat's Gray soon after the client has gone.

`gray serve` needs Unix. On Windows, and when `GRAY_ACP_ARGS` is set, each
session runs its own `gray --stdio` instead, which speaks the same rows.

Gray names a chat when its first message is sent, and ACP needs a name before
that. `~/.gray/acp-serve/sessions/` keeps which `acp-…` session is which Gray
chat, one small file each.

A turn that fails answers `session/prompt` with a JSON-RPC error that carries
Gray's own message.

## Install / run

```sh
cargo build --release          # binary: target/release/gray-acp
# Point your ACP client at the binary, e.g. Zed settings:
#   "agent_servers": { "gray": { "command": "/path/to/gray-acp" } }
gray-acp                       # serve stdio (also: `serve`)
gray-acp --setup               # sign in, in a terminal
gray-acp manifest              # print the sidecar manifest JSON
gray plugin check <repo-dir>   # conformance check via ./plugin.sh
```

Environment:

- `GRAY_ACP_GRAY_BIN` — gray binary to spawn (default: `GRAY_BIN`, else
  `gray` on PATH, else where Gray's installer puts it, since an editor opened
  from the desktop often has a shorter PATH).
- `GRAY_ACP_ARGS` — extra whitespace-split args for `gray --stdio`, e.g.
  `--model openai/gpt-5 --max-turns 20`.
- `GRAY_ACP_DEBUG` — mirror every wire frame + Gray's stderr to stderr.
- `GRAY_ACP_BIN` — override the binary `plugin.sh` execs.

## Try it

```sh
python3 scripts/acp-smoke.py target/debug/gray-acp "Say only the word OK"
SMOKE_CANCEL=1 python3 scripts/acp-smoke.py target/debug/gray-acp "Count to 500"
```

## Tool calls

Gray does its work with shell commands. Each one is read before it is shown, so
the editor gets its kind (read, search, edit, delete, move, fetch or execute),
a short title, and the files and lines it touches. Output is shown while the
command runs, and pictures a tool returns are shown as pictures.

A command that changes files also shows the change as a diff. The folder is
compared before and after each command with a private copy of git's index under
`~/.gray/acp-serve/scratch`, which is deleted when the chat closes. Your own
repository is only read. There is no diff for ignored files, for files over
1 MB, outside the repository or folder, in your home folder, in a folder with
more than 5000 files git does not track, without git, or in a reopened chat.

## Limits (v1, by design)

- **Questions offer their choices only.** A question that wants typed text or
  several choices at once takes one choice.
- **No fs/terminal client capabilities.** gray uses its own tools against
  `cwd`; client-side `fs/*`/`terminal/*` requests are never made.
- **Pictures, PDFs and text files.** Sound and other binary files are refused
  with an error. A linked file is named by its path, and Gray opens it itself.
- **`session/prompt` errors are JSON-RPC errors**, not `stopReason`s —
  except cancellation, which is `stopReason: "cancelled"`.
