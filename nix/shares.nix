# A darwin host's users' homes, and the folders a guest mounts from its hypervisor: each share, a
# folder below the home of each of the hypervisor's users, at its absolute path on the hypervisor,
# under a virtio-fs tag of the path's SHA-256, cut to the 36 bytes a tag holds.
lib: rec {
  home = user: "/Users/${user}";

  shares =
    users: shares:
    lib.concatMap (
      user:
      map (
        share:
        let
          path = "${home user}/${share}";
        in
        {
          inherit user path;
          tag = builtins.substring 0 36 (builtins.hashString "sha256" path);
        }
      ) shares
    ) users;
}
