# Locket

Locket manages a few NixOS and macOS machines from one Nix flake.

You declare your hosts, the apps that they run, their backups, and what you have at Cloudflare, GitHub and Google
Cloud. `locket deploy` shows what would change, asks you, and applies it. The hosts finish the work themselves, so you
can close the terminal meanwhile.

A host keeps a new system only if another host can still reach it. Otherwise it returns to the previous one.

## Example

```nix
{
  name = "home";
  users = [ "user" ];

  hosts.laptop = { platform = "x86_64-linux"; modules = [ ./modules/base ]; };
  hosts.server = { platform = "x86_64-linux"; modules = [ ./modules/base ./modules/photos.nix ]; };

  builder = "server"; # builds the systems of the Linux hosts
  database = "server"; # keeps the log of what happened
  proxy = "server"; # answers the internet
  storage = "file:///srv/locket"; # where the log and the backups are

  apps.site = { hosts = [ "server" ]; hostnames = [ "example.org" ]; };
}
```

`modules/photos.nix` is an ordinary NixOS module. One line in it gives a service a public name, with a certificate:

```nix
locket.serve."photos.example.org".tcp."443" = 8080;
```

The command runs on any of your hosts, as you:

| | |
|---|---|
| `locket diff` | Shows what a deploy would change |
| `locket deploy` | Shows that, asks, and applies it |
| `locket log [host]` | Shows what happened, and why |
| `locket run <host> [program]` | Opens a shell on a host, or runs a program there |
| `locket seal [--random] <path>` | Encrypts a secret, or a new random password, for the hosts that use it |
| `locket read <path>` | Prints a secret, as for `TOKEN=$(locket read <path>) <program>` |
| `locket key` | Prints or restores the key from which every other key is derived |
| `locket new`, `locket new app <name>`, `locket new provider <name>` | Creates the files of a locket, of an app, or of a provider |

## A provider for another service

Locket makes what you have at Cloudflare, GitHub and Google Cloud. For another service, such as your DNS host, you
write a provider: a component in a repository of your own. Begin with a whole example, which has its tests:

```console
$ locket new provider paper
```

To use it, add its flake as an input, and name a folder with your accounts: `accounts.paper = ./accounts/paper;`. The
guide is the [documentation of the crate `provider`](core/provider/src/lib.rs). `cargo doc -p provider --open` shows
it as pages.

## Is it for you?

Use Locket if you run a few machines and want one declaration for their systems, apps, secrets and backups. If you
only deploy NixOS configurations over SSH, [Colmena] or [deploy-rs] is simpler.

[Colmena]: https://github.com/zhaofengli/colmena
[deploy-rs]: https://github.com/serokell/deploy-rs

**It needs**

- Nix with flakes, on the computer that you begin from.
- Hosts with Linux on x86-64 or Arm, or Macs with Apple silicon. A Linux host starts by UEFI.
- Time for the first command, which compiles Locket. There is no binary cache.

**You should know**

- Locket decides the disk layout of a NixOS host, and `/` is empty after each start. An installed NixOS cannot join as
  it is. Disk encryption is not supported.
- The log and the backups are in a bucket of Google Cloud Storage, or in a folder of one host. With a folder, only
  that host is backed up.
- Locket makes DNS records at Cloudflare. Elsewhere you make them yourself, or write a provider.
- `locket.serve` is for public names. There is no way yet to serve something to your own devices alone.
- Whoever can deploy can become `root` on every host, and read every secret. That is each user of each host.
- Hosts connect to each other directly where they can, and otherwise through the public relays of [iroh]. What they
  send is encrypted from host to host.
- If you have two hosts, leave both on until a deploy is done. A host that no other host answers for ten minutes
  returns to its previous system.

[iroh]: https://www.iroh.computer

## Documentation

- [Your first host](docs/first-host.md): from an empty disk to a shell on the host.
- [Write an app](docs/apps.md): a WebAssembly component that answers HTTP.
- [Secrets](docs/secrets.md): encrypt an API key, and what to do if it leaks.
- [Backup and recovery](docs/backup.md): restore a folder, a host, or everything.
- [The design](DESIGN.md): how it works, beginning with one deploy.
- [What Locket guarantees](SPECIFICATION.md), one sentence for each rule.
- The options of `locket.nix` and of a host's modules: `nix build github:something-in-reality/locket#options`.

Locket is under the [MIT license](LICENSE).
