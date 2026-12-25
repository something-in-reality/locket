# locket

Locket is one way to use all of your computers.

You describe them in one directory of files: your machines, your accounts, and the apps you run on them.
`locket deploy` makes it so, and `locket run <host>` puts you on any of them.

**A caller calls a component, and what happens is an event.** A shell, a deploy, a build, a saved note and a
failed service all work this way.

## Concepts

A **declaration** says what should be: your files as one document, signed by the machine that you deployed from. Each
**host** is a machine, and runs `locketd`, which runs what the newest declaration says. A **component** is a program
placed on hosts, and an *app* is one that you write. You are the same **user** on each host that lists you. What happens
is an **event** in one ordered log, from which all state is derived. [`CLAUDE.md`](CLAUDE.md) is the design, short enough
to read whole.

Components are WebAssembly, written against WASI 0.3. One of them is a door to everything else: `unsafe`
runs any program on its host, so what can do anything to a machine says so in its world.

You keep one secret, the locket's key. Every other one is derived from it by name, or sealed to the machines
that need it.

## What it does

- Nix builds each host's system from your modules, on the host that you name the builder. The others copy it.
- A host keeps a new system once another host answers it. Otherwise it goes back to the one before.
- What you have at Cloudflare, GitHub and Google Cloud, and guests on a Mac, follow your files too. Locket
  changes only what it made itself.
- One host faces the internet. It serves your apps' hostnames over HTTPS, and orders their certificates.

## The command

| | |
|---|---|
| `locket diff` | What a deploy would do: each host is asked what it would change |
| `locket deploy` | Shows that, asks, and hands it over. Your hosts do the rest |
| `locket log [host]` | What happened, and why |
| `locket run <host>` | A shell on a host. With a program after it, that program |
| `locket seal <path>` | Seals a secret for the hosts that read it |
| `locket seal --random <path>` | Makes a password, and seals it |
| `locket seal` | Seals the secrets again that other hosts read now, as `locket deploy` does |
| `locket read <path>` | Prints a sealed secret, as for `TOKEN=$(locket read <path>) <program>` |
| `locket key` | Prints or restores the locket's key |
| `locket new [name]` | A new locket in this directory |
| `locket new app <name>` | A new app, in the directory of its name |

It runs on any of your hosts, as you. Only `key`, `new` and a new machine need the locket's key. The command says so, and
changes nothing until you run it on the machine that has the key.

## Beginning

In an empty directory:

```console
$ nix run github:something-in-reality/locket -- new home
```

This writes a flake, `locket.nix` and a first module, and creates the key. Keep a copy of the key somewhere else:
nothing can replace it. `locket.nix` shows how to add a host. A whole locket, with every word you can write, is
`nix/checks/chain/chain/home.nix`, and `nix build github:something-in-reality/locket#options` is the reference.

## A bucket

With `storage = "gs://home-example";` the log and the backups are in a bucket of Google's, which a project in
`accounts/google-cloud/default.nix` makes: `example.buckets.location = "us-central1";`. Its objects are read and written by
a service account of their own, which you make once, and whose key goes through a pipe into a sealed file:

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

For another key, repeat the last command, deploy, and delete the old one once each host has a newer backup. Every host
with a backup has the key, which opens the whole bucket. It can't change the bucket, which keeps what is deleted for 30 days.

## An app

An app is a component that exports `wasi:http/handler`, and nothing in it is locket's. In the locket's directory:

```console
$ locket new app site
```

This writes `site/`: a flake with the app's settings, its world, and its code, which greets. The app is an input of the locket's
`flake.nix`, built with the locket's own toolchain:

```nix
inputs.site = {
  url = "path:./site";
  inputs.locket.follows = "locket";
};
```

`locket.nix` says where it runs and what it serves, and `locket deploy` makes it so:

```nix
apps.site = {
  hosts = [ "server" ];
  hostnames = [ "example.org" ];
};
```

The app's flake says its settings, topics and memory, and its world what it may call. It sets nothing else of a host. An app
that needs a service of the system has a module for it, which each of those hosts lists:

```nix
hosts.server.modules = [
  ./modules/base
  inputs.site.nixosModules.default
];
```

Any other host of WASI serves it too. The first command builds it, the second serves it at `http://localhost:8080`:

```console
$ nix build ./site
$ wasmtime serve --env greeting=hello result/component.wasm
```

## Backups, and beginning again

Each host saves the folders that your modules name in `locket.state`, and those of its services, to the locket's
`storage` each hour. They are encrypted with a password made from the locket's key. It keeps 48 hourly backups, 14
daily, 4 weekly and 6 monthly.

- `sudo locket-restore <folder>` puts back a folder, or a file, as the newest backup has it, and a second word names an
  older one. What the backup does not have stays, and so do the folder's own owner and mode, and the links that your
  modules make. It fetches the whole folder, and needs room for that beside the old one.
- `sudo locket-backup snapshots` lists them. `locket-backup` is [rustic](https://rustic.cli.rs) for this host's
  backups, and takes all that rustic takes.
- A NixOS host that is new, or lost its disk, restores itself before its services start. If you install the machine
  yourself, create the empty file `/persist/var/lib/locket-restore/new` before it first starts. On a Mac, restore each
  folder.
- A backup that fails starts again: on NixOS ten times, half a minute apart, and on a Mac with the next hour.
- If you give `storage` another address, the log begins empty there. To keep it, stop `locketd` on the database's host and
  copy the folders `log` and `files` to the new address before you deploy, as with
  `gcloud storage cp -r gs://old/log gs://old/files gs://new`. Each host begins its backups anew, and the older ones stay
  where they are.
- The log, its files and the backups are in the storage alone. Choose a bucket that keeps the versions of its objects: they
  bring back what somebody deleted. After you put back a log from an older version, restart every host.

**If every machine is gone,** you need the 24 words, the names of the locket and of a host, the address of its `storage`,
and a login at the provider that has the bucket: the words open what is in it, and not the account. On any computer with
`nix`, type the words, and have the password of the host's backups printed, which `nixos` or `nix-darwin` made there:

```console
$ nix run github:something-in-reality/locket -- key import
$ nix run github:something-in-reality/locket -- key secret home laptop/nix-darwin backup > password
```

Log in, and rustic lists and restores without a locket. The restored files are the ones that a deploy begins from:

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

For a `storage` that is a folder, `repository = "<folder>/backup/<host>"` stands in place of the bucket's `options`.
Delete `password` afterwards.
