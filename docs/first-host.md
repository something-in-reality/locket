# Your first host

This guide takes one machine from an empty disk to `locket run server`. You need the machine, a USB stick, and another
computer with [Nix](https://nixos.org/download) and flakes.

**Locket decides the layout of the disk, and `/` is empty after each start.** The machine keeps what is below
`/persist` on its disk, `/nix` among it. Locket brings back each folder that a service or `locket.state` names.
Everything else is gone after a restart. So a machine that has NixOS already is installed again, and **this guide
erases its disk**.

The machine needs UEFI, with Secure Boot off, and a way to the internet by cable.

## 1. Create the files

On your computer, in an empty directory:

```console
$ mkdir home && cd home
$ nix run github:something-in-reality/locket -- new home
     Created key /home/user/.config/locket/key (id 0823640fb9836b49…)
     Created locket home
```

The first run compiles Locket, which takes a while.

The files are `flake.nix`, `locket.nix`, and a module in `modules/base/`. The key is not in the directory. Every other
key and password is derived from it, so print it, write the words on paper, and keep the paper:

```console
$ nix run .#locket -- key export
```

## 2. Describe the host

Replace `locket.nix`:

```nix
{
  name = "home";
  users = [ "user" ];

  hosts.server = {
    platform = "x86_64-linux"; # or "aarch64-linux"
    modules = [ ./modules/base ];
  };

  builder = "server";
  database = "server";
  storage = "file:///srv/locket";
}
```

One host builds the systems, one keeps the log of what happened, and `storage` is where the log and the backups are.
With one host, that is the same host each time. To back up to a second disk or a bucket, see [Backup and
recovery](backup.md).

The user needs a password for the machine's own screen and for `sudo`. Print the hash of one:

```console
$ nix run nixpkgs#mkpasswd
Password:
$y$j9T$…
```

Write it in `modules/base/nixos.nix`. `locket.state` keeps the folder in which you will have these files on the
server:

```nix
{
  system.stateVersion = "27.05";

  # Survives a restart, and is backed up.
  locket.state = [ "~/home" ];

  users.users.user = {
    extraGroups = [ "wheel" ];
    hashedPassword = "$y$j9T$…";
  };
}
```

## 3. Make the host's first files

```console
$ nix run .#locket -- key credential server ../first
     Created first files of server in ./../first
note: install them on server before its `locketd` starts: `locket.cred` at `/boot/loader/credentials/locket.cred`, and `declarations` at `/var/lib/locket/kernel/declarations`
```

`locket.cred` is the key of this one host. `declarations` says what your files say, signed. Step 5 puts both in their
places.

Keep `first` outside the directory `home`: Nix copies that directory to a place that every user of the computer can
read.

If you change a file of `home` before step 5, delete `first` and make it again.

## 4. Start the installer

Write the [NixOS minimal image](https://nixos.org/download/#nixos-iso) to the USB stick, and start the machine from
it. On the machine, set a password for the installer's user, and print the machine's address:

```console
$ passwd
$ ip -brief address
```

From your computer, copy both directories to it, and log in:

```console
$ scp -r ../home ../first nixos@192.0.2.10:
$ ssh nixos@192.0.2.10
$ sudo -i
# cd /home/nixos
```

## 5. Install

Find the name of the disk with `lsblk`. Here it is `/dev/sda`. **The first command erases it.**

```console
# sgdisk --zap-all --align-end --new=1:0:+1G --typecode=1:ef00 --change-name=1:esp --new=2:0:0 --change-name=2:persist /dev/sda
# udevadm settle
# mkfs.vfat -F 32 /dev/disk/by-partlabel/esp
# mkfs.ext4 /dev/disk/by-partlabel/persist
```

Locket finds the two partitions by their labels, `esp` and `persist`. Mount them as the host will have them, with a
`/` in memory:

```console
# mount --mkdir -t tmpfs -o mode=0755 none /mnt
# mount --mkdir -o umask=0077 /dev/disk/by-partlabel/esp /mnt/boot
# mount --mkdir /dev/disk/by-partlabel/persist /mnt/persist
# mkdir -p /mnt/persist/nix /mnt/persist/etc
# touch /mnt/persist/etc/machine-id
# mount --mkdir --bind /mnt/persist/nix /mnt/nix
```

Put the first files in their places. What the host has at `/var/lib/locket` is on the disk at
`/persist/var/lib/locket`:

```console
# install -D -m 0600 first/locket.cred /mnt/boot/loader/credentials/locket.cred
# install -D -m 0600 first/declarations /mnt/persist/var/lib/locket/kernel/declarations
# install -D /dev/null /mnt/persist/var/lib/locket-restore/new
```

The last file is empty. It says that the disk is new, so the host restores its backup if there is one.

Install the system, and restart without the USB stick:

```console
# nixos-install --flake ./home#server --no-root-passwd
# umount -R /mnt
# reboot
```

`nixos-install` builds the system on the machine, Locket included.

## 6. Log in

The first start takes longer than later ones. `locketd` compiles its components, whose result it keeps, and
makes the password of the backups. Then the host looks for a backup. The screen says so, among other lines:

```text
This host waits for file:///srv/locket, which may have a backup of it. Until that answers, no service
starts that has a state, and nobody but root logs in. To start without the backup: rm /var/lib/locket-restore/new
… loading `nixos`, which is compiled first unless the cache has it
…
No backup of this host in file:///srv/locket, so it begins empty
```

Log in as `user`, with your password:

```console
$ locket run server hostname
server
$ locket log
Dec 25 15:55:52    Deploying 1 by the locket's key
Dec 25 15:55:52      Running 1 on server
```

`locket run server` without a program opens a shell. On any other host of yours that lists `user`, the same command
opens the same shell, without a password.

Your computer is not a host yet, so there the command works in one way only: as `root`, with the locket's key. That is
for repair:

```console
$ nix run .#locket -- run --recover server
```

## 7. Deploy a change

`locket deploy` runs on a host, as one of its users, and needs the files there. From your computer, in the directory
`home`, copy them to the folder that `locket.state` keeps:

```console
$ tar -c . | nix run .#locket -- run --recover server 'tar -x -C /home/user/home && chown -R user:users /home/user/home'
```

Or clone them there, if you have them in a Git repository. Then, on the server:

```console
$ cd ~/home
$ locket diff
$ locket deploy
```

The server does not need the locket's key for that. Only a deploy that adds a host does.

## What was tried

| Step | |
|---|---|
| 1, 3 | Run as they are here, with a key made for it |
| 2 | Evaluated, for x86-64 and for Arm |
| 4 | **Not tried** |
| 5, 6 | Run in a virtual machine with Arm. In place of `nixos-install --flake`, which needs the internet, it was `nixos-install --system` with the same system |
| `run --recover`, 7 | **Not tried**. They need the internet |
