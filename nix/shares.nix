# A darwin host's users' homes, and the folders a guest mounts from its hypervisor. A share is a
# folder at one path relative to its user's home on both hosts: on the hypervisor below
# `/Users/<user>`, on the guest below the account's own home. Its virtio-fs tag is the SHA-256 of
# its path on the hypervisor, cut to the 36 bytes a tag holds.
lib:
let
  home = user: "/Users/${user}";
in
{
  inherit home;

  # Each of `shares` of each of `users`: its user, its path below the home `homeOf` gives the
  # user on the host that asks, and its tag.
  shares =
    homeOf: users: shares:
    map
      (
        { user, share }:
        {
          inherit user;
          path = "${homeOf user}/${share}";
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
