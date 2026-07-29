# A person: an ordinary module setting users.users.dyl. The account's
# existence implies no persisted home — the declaration below is the policy,
# and dropping it makes the home fully ephemeral.
{
  nixos = {
    users.users.dyl.isNormalUser = true;
    belmont.persist = [
      {
        directory = "/home/dyl";
        user = "dyl";
        group = "users";
        mode = "0700";
      }
    ];
  };
}
