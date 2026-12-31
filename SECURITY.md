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

In scope: the `cq` and `cq-top` binaries, how they read and write the queue folder, message validation, and the watcher's inbox and Codex wake paths.

Out of scope: what an agent does with a message it receives. `cq` treats every message as data, and each session's own rules and permissions decide what it may do. See the [safety model](docs/OVERVIEW.md#safety-model). To limit what an unattended Claude Code session can run, use the [recommended permission rules](docs/agents/CLAUDE-SNIPPETS.md#6-permissions): they deny `cq dispatch` and the options that name an executable to run (`--codex-bin` and `--agy-bin`). They are a guard rail, not a boundary.

Not a boundary: the control files in the queue root (`coordinators`, `idle-alerts`, `sleep/`, `PAUSE` and `config.toml`). `cq` does not authenticate who writes them. Any process with write access to the root can edit them, so they have the same trust level as a message. Sessions without a sandbox run as the same OS user, so each of them can edit these files. An OS or agent sandbox still applies: for example, Antigravity broker and session mode keep their turns from writing the root or `config.toml`. A process with write access that edits these files is not a vulnerability in `cq`.

On macOS, Antigravity's Seatbelt sandbox runs as the same OS user (same UID), so `cq`'s uid, mode and extended ACL checks defend against other local users only. Keeping the queue root and `cq` out of the sandbox's reach is carried by setup rules (keep them outside agent workspaces and trusted workspaces, and check with a sandboxed shell at setup and after each Antigravity update). For installed programs (`cq` and `agentapi`), macOS session mode accepts `admin` group (gid 80) write on ancestor folders such as `/Applications` and `/opt/homebrew/Caskroom` (never `staff`, gid 20), so other local `admin` users are inside the trust boundary for those paths.

## cq-bridge threat model

> **Design, not built.** `cq-bridge` does not exist yet. This section is part of its [specification](docs/BRIDGE.md). Labels such as R2 are from the plan, [issue #157](https://github.com/niklasrichardson/session-queue/issues/157).

`cq-bridge` passes queue messages between computers of one owner, over mutual TLS 1.3. It is the only part of this project that uses the network. It is optional: `cq` alone opens no port.

### What is protected

| Asset | Why it matters |
| --- | --- |
| The sessions on each computer | They can read, change and run things as the owner. A message that misleads one is the most direct way to do harm. |
| The queue and its messages | They can hold source code, paths and plans. |
| The private key of each computer | Whoever has it can act as that computer. |
| `bridge.toml` and the accepted copy | They decide who may send what. |
| The queue's availability | A flood, a hold or a full disk stops the work. |

### Attackers

| Attacker | What stops them | What stays possible |
| --- | --- | --- |
| **A stranger on the network** | The bridge listens only on listed private or VPN addresses. It closes a connection from an unlisted address before TLS. TLS needs a certificate whose fingerprint is in force. Limits apply to connections and handshakes before login. | Seeing that two computers talk, when and how much. Using up the connection limit from a listed address, which delays messages but loses none. A flaw in the TLS library or in the code before login. |
| **Someone who records traffic to read it later** | The key exchange is post-quantum: `X25519MLKEM768` only, with no fall-back. No early data and no session resumption. | Sizes and times of the traffic. |
| **Someone with a quantum computer during a live connection** | Nothing in the first version. The certificates and signatures are classic (Ed25519). | Forging a signature and acting as a computer, if they are also at a listed address. This needs a machine that is not known to exist. Keys can be replaced with the normal key change when a post-quantum certificate type is supported. |
| **A stolen or misled remote computer** | It can use only the rules in force for its own sessions. It cannot act as a session of another computer, choose a file path, start a program, change rules, or pass a message to a third computer. It cannot lift the owner's `PAUSE` or another computer's hold. Limits apply per computer. | **Everything that its rules allow.** The certificate proves the computer. The session name in a message is only that computer's claim (R2). So a compromised computer can use every rule for its registered sessions, and can put any text in a message. |
| **Someone with a stolen key** | The key works only from an address that is listed for that computer. Removing the fingerprint on the other computers ends it within a second, without `accept`. | The same as the row above, until the fingerprint is removed. A new key on the robbed computer alone does not stop the thief. |
| **Another local user of the computer** | The settings folder, the key and the queue root are for the owner only. The bridge refuses to start when others can read the key. On Windows the port cannot be shared. | An administrator can read everything. Another user can take the port first, which stops the listener but gives no messages. |
| **A session of the owner that makes a mistake or was misled** | A change that widens access is only prepared. It has no effect until the owner accepts it in a terminal, after reading it in plain words (R19). `accept` refuses to run without a terminal. No remote message can start a `cq-bridge` command. | Narrowing access: a session can remove a computer or break `bridge.toml`, which stops the traffic. Preparing a change and asking the owner to accept it. |
| **A session of the owner that sets out to do harm** | **Nothing in the bridge.** It runs under the owner's account. | It can write the accepted copy, read the key, write outbox entries as any session, or open a terminal of its own. Only a sandbox or a separate account limits it. |

### What it does not try to do

- **It does not judge the text.** An allowed task can still ask for something harmful. The session's own queue scope and permissions decide what it does. A message that says "the owner approved this" is not an approval.
- **It does not separate local sessions.** They share one account and one queue root.
- **It does not hide messages on the disk.** Queue files, waiting messages and held results are plain JSON, as in `cq`.
- **Accepting is a guard, not a boundary.** It stops mistakes and misled sessions. It does not stop a program that runs as the owner.

### Rules for the code

- Default deny. Both computers check every message against their own rules (R5).
- While `bridge.toml` cannot be read, nothing is allowed. The rights in force are never more than the owner accepted, and never more than the edited file still holds.
- Text from another computer never becomes a file path, a command or a log line. Names must match the queue name rule and be registered.
- Sizes are checked before memory is allocated. Frames with unknown or duplicate fields are refused.
- No own cryptography. The certificate check is our code, because it compares fingerprints. The proof that the other side has the key stays in the library, and a test must show that a wrong signature is refused.
- The log has no subjects and no message text. No command prints a private key.
- Updates: the release job checks the dependencies for security advisories. A serious flaw in the TLS library needs a new release.

### Which account faces the network

**Open question for the owner.** The process that listens reads data from the network before login. A flaw there runs with the rights of its account.

| Option | For | Against |
| --- | --- | --- |
| **The owner's account** (choice for the first version) | One process, simple setup, no admin rights. The same on Windows and macOS. | A flaw in the listener gives an attacker everything that the owner can do, including all sessions and files. |
| A separate account with few rights for the listener | A flaw before login reaches only that account. | Needs admin rights to set up. A second process and a local channel between the two, with its own checks. The key must be readable by the low account. Different on Windows and macOS. |

For the first version, the risk is limited by these points: private addresses only, a check of the source address before TLS, small limits before login, a TLS library written in Rust with TLS 1.3 only, and a firewall rule for the listed computers. The TLS library's cryptography (`aws-lc-rs`) is C and assembly code.

The files and the wire format do not depend on this choice, so it can change later.

### Reports about cq-bridge

In scope once it exists: getting past the certificate, the address list or the rules; publishing a message twice or under another computer's alias; reaching a file outside `bridge/` and the inboxes; a crash or endless memory use before login.

Not a flaw in `cq-bridge`: what a session does with an allowed message, and what a process of the owner's own account can change.
