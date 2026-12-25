# Secrets

You keep one key. Locket derives from it every password and key that nobody has to choose. A secret that somebody else
gave you, such as an API key, is an encrypted file beside what uses it, and you can commit it to Git.

To encrypt a secret and use it in a service:

```console
$ locket seal modules/photos/root/run/secrets/photos.env.secret
secret for modules/photos/root/run/secrets/photos.env.secret:
      Sealed modules/photos/root/run/secrets/photos.env.secret
$ git add modules/photos
```

```nix
systemd.services.photos.serviceConfig.EnvironmentFile = "/run/secrets/photos.env";
```

After `locket deploy`, the service reads it at `/run/secrets/photos.env`.

## Encrypt a secret

`locket seal <path>` asks for the value, and does not show what you type. The path ends in `.secret`. The value can
also come from another program:

```console
$ some-program | locket seal modules/photos/root/run/secrets/photos.env.secret
$ locket seal --random modules/photos/root/run/secrets/admin-password.secret
```

The second makes a new password, which nobody has to see.

- To change a secret, seal the same path again, and deploy.
- **An empty input is sealed too.** If the program before the `|` fails, seal the secret again.
- The command runs on any of your hosts, or where the locket's key is.

`locket read <path>` prints a secret, as for `TOKEN=$(locket read <path>) <program>`.

## Where a secret goes

A file `<path>.secret` in a module is decrypted at `<path>` on each host that has the module. It is only in memory,
never on a disk or in the Nix store. The module is a folder in the directory of your `locket.nix`: one that comes from
another flake has no secret of its own.

| In the module | On the host | Who can read it |
|---|---|---|
| `root/run/secrets/<name>.secret` | `/run/secrets/<name>` | `root`, and each service that loads it |
| `root/etc/<path>.secret` | `/etc/<path>` | `root` |
| `home/<path>.secret` | `~/<path>` of each user of the host | that user |

A service that does not run as `root` gets the secret from systemd:

```nix
systemd.services.photos.serviceConfig.LoadCredential = "password:/run/secrets/photos-password";
```

It then reads the file `password` in `$CREDENTIALS_DIRECTORY`. On NixOS a service starts again when a secret changes
that its unit names. `locket diff` warns of a secret below `/run/secrets` that no service names.

**The token of an account** is `token.secret` in the account's folder, such as `accounts/cloudflare/token.secret`. Only
the host that `builder` names uses it.

**An app** gets a secret by name, in `locket.nix`:

```nix
apps.site.secrets.api-key = ./site/api-key.secret;
```

The app imports `locket:key/open` in its `world.wit`, and asks for `api-key`. No other app can open it. The app's own
flake cannot give it a secret: only your files can.

## Who can decrypt a file

- each host that uses the secret, and there only what uses it,
- each host that has a user,
- the locket's key.

The file says so itself, and `locket diff` shows when that changes. If you add the module to another host,
`locket deploy` encrypts the file again for that host. **Commit the file afterwards.** That does not need the locket's
key.

A host that no longer uses a secret has read it already, and `locket diff` says so. If you no longer trust that host,
change the secret where it was issued.

The files are in the format of [age](https://age-encryption.org), with keys that are meant to resist a quantum computer
too.

## The locket's key

It is the file `~/.config/locket/key` on the computer on which you ran `locket new`. You can write it down as 24 words:

```console
$ locket key export
```

Print the words, and keep the paper. **Nobody can replace this key.** Without it you can still deploy, but not add a
host, nor read a backup once its host is gone.

`locket key import` asks for the words, and writes the file again. You need the key

- to add a host,
- to name another `builder`,
- to log in to a host that is broken: `locket run --recover <host>`,
- to read a backup without its host, as in [Backup and recovery](backup.md).

Each host stores a key of its own, derived from the locket's key and the host's name. It cannot derive the key of
another host, nor the locket's. From these keys come the password of a host's backups, the key of each certificate, and
the keys by which hosts recognize each other. You never see them, and there is nothing to encrypt.

## If somebody takes a host

What they get depends on whether the host has a user:

| | A host with no user | A host with a user, or the `builder` |
|---|---|---|
| Secrets | Those that this host uses | All |
| Other hosts | It cannot deploy, or log in to them | It can deploy to them, so it can do everything |
| The log | It can read what Locket did, and what its own apps wrote | All |
| Backups of other hosts | In a bucket, it can delete them and the log, but not read them | All |

So let a host that faces the internet have no user, if you can do without a shell on it. Use a bucket that keeps old
versions of its objects: they bring back what somebody deleted.

To shut the host out, from another host:

1. Take it out of `locket.nix`, and deploy. No other host answers it from then on. If it was the `builder`, name another
   one, which needs the locket's key.
2. Change every secret that it could decrypt, first where it was issued, then with `locket seal`. Change the key of the
   bucket too.
3. Deploy again.

If you install the machine again, give it another name. A host's keys follow from its name, so under the old name it
would have the keys that were taken.

## If a secret leaks

**A sealed secret.** Issue a new one, revoke the old one, `locket seal` the new one at the same path, and deploy. The
old value stays in the history of your Git repository, for whoever could decrypt it then. That does no harm once it is
revoked.

**Something that Locket derives,** such as the password of a backup. It cannot be changed alone, as it follows from the
name of the host. Give the host another name, or begin again as below.

**The locket's key.** Whoever has it can log in to every host as `root`, and read every secret and backup. There is no
command that replaces it. Make a new key, install every host again with first files made from it, give `storage` another
address, and replace every sealed secret. Keep the old key for as long as you need the old backups. A Mac that you do
not erase still has what it ran under the old key: delete `/Library/Application Support/locket/state/kernel` before you
put its first files there.
