# Backup and recovery

Each host backs up its state every hour, encrypted, to the `storage` of `locket.nix`. A NixOS host that lost its disk
restores itself when you install it again.

To put back one folder as it was in the newest backup:

```console
$ sudo locket-restore /home/user/notes
```

## What is backed up

- The `StateDirectory` of each systemd service. You need not name it.
- Each folder in `locket.state`, an option of the host's modules:

  ```nix
  locket.state = [
    "~/notes"          # in the home of each user of the host
    "/var/lib/samba"
    "!~/downloads"     # survives a restart, and is not backed up
  ];
  ```

On NixOS, a folder that is neither of these is gone after a restart, because `/` is empty at each start. A Mac keeps
everything, and backs up what `locket.state` names.

Never in a backup: the locket's key, the host's credential, and secrets that are opened on the host.

A host keeps 48 hourly backups, 14 daily, 4 weekly and 6 monthly. A backup that fails is tried again: on NixOS ten
times, half a minute apart, and on a Mac an hour later. `locket diff` warns of a host whose newest backup is more than
a day old.

## Where it is stored

| `storage` | |
|---|---|
| `gs://<bucket>` | Every host is backed up, each with a password that no other host has |
| `file:///<folder>` | A folder on the host that `database` names. **Only that host is backed up** |

A folder can be on a disk of its own: mount the disk with `fileSystems`, at that folder or above it.

### Make a bucket

A project of Google Cloud makes the bucket. Name the project in `accounts/google-cloud/default.nix`:

```nix
{ example.buckets.location = "us-central1"; }
```

and in `locket.nix`:

```nix
storage = "gs://home-example";
accounts.google-cloud = ./accounts/google-cloud;
```

The log and the backups are read and written by a service account, which you make once. Its key goes through a pipe
into a sealed file:

```console
$ nix shell nixpkgs#google-cloud-sdk
$ gcloud iam service-accounts create locket-storage --project example
$ gcloud projects add-iam-policy-binding example --role roles/storage.objectUser \
    --member serviceAccount:locket-storage@example.iam.gserviceaccount.com \
    --condition 'title=home-example,expression=resource.name == "projects/_/buckets/home-example" || resource.name.startsWith("projects/_/buckets/home-example/")'
$ gcloud iam service-accounts keys create - \
    --iam-account locket-storage@example.iam.gserviceaccount.com |
    locket seal accounts/google-cloud/storage.secret
```

Each host that is backed up has this key, and it opens the whole bucket. So a host that somebody takes can delete the
backups of the others, but not read them. The bucket keeps what is deleted for 30 days, and the key cannot change
that.

To change the key, repeat the last command and deploy. Delete the old key once each host has a newer backup.

## Restore a folder or a file

`locket-restore` takes a path and, if you want an older backup, its id:

```console
$ sudo locket-backup snapshots
$ sudo locket-restore /home/user/notes 1a2b3c4d
```

- Files that the backup does not have stay.
- The folder keeps its owner and its mode.
- Links that your modules made stay.
- It fetches the whole folder first, so it needs that much free space.

`locket-backup` is [rustic](https://rustic.cli.rs) with this host's repository. It takes every command of rustic.

## Restore a host

**NixOS.** Install the host again under the same name, as in [Your first host](first-host.md). The empty file
`/persist/var/lib/locket-restore/new`, which you create there, tells it to restore itself. No service with state
starts, and nobody but `root` can log in, until the backup is back. What is on other disks stays as it is. The log
names those folders. If such a disk is lost too, run `locket-restore <folder>`.

The host reads the backup once `locketd` has compiled its components, which it does at a first start. If the storage
does not answer, the host waits for it. To start without the backup, delete
`/var/lib/locket-restore/new` on the host, and restart it.

**macOS.** Install the Mac again, and restore each folder with `locket-restore`.

## Recover everything

If every machine is gone, you need:

- the 24 words of the locket's key,
- the name of the locket, and of a host,
- the address of the `storage`, and a login that can read it. The words decrypt a backup, but do not give access to a
  bucket.

On any computer with Nix, enter the words, and print the password of the host's backups. The host is named with what
switches its system: `server/nixos` for a NixOS host, or `laptop/nix-darwin` for a Mac.

```console
$ nix run github:something-in-reality/locket -- key import
$ nix run github:something-in-reality/locket -- key secret home laptop/nix-darwin backup > password
```

Then restore with rustic alone. For a bucket:

```console
$ nix run nixpkgs#google-cloud-sdk -- auth application-default login
$ cat > backup.toml
[repository]
repository = "opendal:gcs"
password-file = "password"
options = { bucket = "home-example", root = "/backup/laptop/" }
$ nix run nixpkgs#rustic -- -P ./backup snapshots
$ nix run nixpkgs#rustic -- -P ./backup restore latest:/home/user/code ./code
```

For a folder, write `repository = "<folder>/backup/<host>"`, and leave out `options`.

Delete `password` afterwards. Once you have the directory of your `locket.nix` back, install the first host from it.

## Move the storage

If you give `storage` another address, the log and the backups begin empty there. The old ones stay where they are.

To take the log with you, copy it before you deploy:

1. Stop `locketd` on the host that `database` names: `sudo systemctl stop locket`.
2. Copy the folders `log` and `files` to the new address, such as
   `gcloud storage cp -r gs://old/log gs://old/files gs://new`.
3. Change `storage`, and deploy from another host. If this is your only host, start `locketd` again first. What it
   writes until the deploy stays at the old address.

After you put back an older version of a log, restart every host.
