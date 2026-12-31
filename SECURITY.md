# Security policy

## Supported versions

Only the latest release on `main` gets security fixes.

## Report a vulnerability

Please do not open a public issue for a security problem.

1. Open the repository's **Security** tab.
2. Select **Report a vulnerability**.
3. Describe the problem, the `cq` version (`cq --version`), and the steps to reproduce it.

This is a personal project, so replies are best effort. The reply comes in the private advisory thread.

## Scope

In scope: the `cq`, `cq-top` and `cq-tray` binaries, how they read and write the queue folder, message validation, and the watcher's inbox and Codex wake paths.

Out of scope: what an agent does with a message it receives. `cq` treats every message as data, and each session's own rules and permissions decide what it may do. See the [safety model](docs/OVERVIEW.md#safety-model). To limit what an unattended Claude Code session can run, use the [recommended permission rules](docs/agents/CLAUDE-SNIPPETS.md#6-permissions): they deny `cq dispatch` and the options that name an executable to run (`--codex-bin` and `--agy-bin`). They are a guard rail, not a boundary.

Not a boundary: the control files in the queue root (`coordinators`, `idle-alerts`, `sleep/`, `PAUSE` and `config.toml`). `cq` does not authenticate who writes them. Any process with write access to the root can edit them, so they have the same trust level as a message. Sessions without a sandbox run as the same OS user, so each of them can edit these files. An OS or agent sandbox still applies: for example, Antigravity broker and session mode keep their turns from writing the root or `config.toml`. A process with write access that edits these files is not a vulnerability in `cq`.

On macOS, Antigravity's Seatbelt sandbox runs as the same OS user (same UID), so `cq`'s uid, mode and extended ACL checks defend against other local users only. Keeping the queue root and `cq` out of the sandbox's reach is carried by setup rules (keep them outside agent workspaces and trusted workspaces, and check with a sandboxed shell at setup and after each Antigravity update). For installed programs (`cq` and `agentapi`), macOS session mode accepts `admin` group (gid 80) write on ancestor folders such as `/Applications` and `/opt/homebrew/Caskroom` (never `staff`, gid 20), so other local `admin` users are inside the trust boundary for those paths.

## cq-tray

[cq-tray](docs/TRAY.md) starts programs. Its config, `watchers.toml`, names the `cq`, `codex` and `agy` executables that it runs, also at every logon if **Start at Windows logon** is on. Anyone who can write that file can run code as you.

- The config lives in cq's settings folder, `.cq` in your home folder (or `CQ_CONFIG_DIR`), not in the queue root, because the queue root is not a boundary. The app refuses a settings folder inside the queue root. On macOS and Linux, a settings folder that cq creates has mode 0700.
- Paths must be absolute and on a local drive. The app always passes `--codex-bin` or `--agy-bin`, so `cq` never looks one up on `PATH`. Nothing runs through a shell, and the app never takes a prompt, path or ID from a queue message.
- **The change check is a guard rail, not a boundary.** The app starts watchers only from the copy that you last accepted, `accepted.toml` in `.cq/state/tray`, and shows a changed path before you accept it. Any process of your user can write both files, so the check catches mistakes and careless agents, not a determined local process. Keep agent workspaces and sandbox write grants away from the settings folder.
- **Import** reads `watchers.json` from the queue root, so it trusts none of its paths: a relative or `PATH` path is left empty for you to fill in, and the result waits for **Accept**.
- The app writes only in its settings folder and in two places under `HKEY_CURRENT_USER`: the Run value `cq-tray` and the toast key `Software\Classes\AppUserModelId\cq.Tray`. It needs no admin rights. [How to remove them](docs/TRAY.md#remove-what-cq-tray-writes).

A process of your own user that edits the settings folder is not a vulnerability in cq-tray.
