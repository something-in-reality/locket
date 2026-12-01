# A darwin host's users' homes, and the folders a guest mounts from its hypervisor. A share is a
# folder at one path relative to its user's home on both hosts: on the hypervisor below
# `/Users/<user>`, on the guest below the account's own home. Its virtio-fs tag is the SHA-256 of
# its path on the hypervisor, cut to the 36 bytes a tag holds.
lib:
let
  home = user: "/Users/${user}";

  # The directories between `home` and `share`, a path relative to it, outermost first.
  parents =
    home: share:
    let
      names = lib.splitString "/" share;
    in
    map (depth: "${home}/${lib.concatStringsSep "/" (lib.take depth names)}") (
      lib.range 1 (lib.length names - 1)
    );
in
{
  inherit home;

  # Each of `shares` of each of `users`: its user, its path below the home `homeOf` gives the
  # user on the host that asks, the directories between that home and the path, and its tag.
  shares =
    homeOf: users: shares:
    map
      (
        { user, share }:
        {
          inherit user;
          path = "${homeOf user}/${share}";
          parents = parents (homeOf user) share;
          tag = builtins.substring 0 36 (builtins.hashString "sha256" "${home user}/${share}");
        }
      )
      (
        lib.cartesianProduct {
          user = users;
          share = shares;
        }
      );
}
