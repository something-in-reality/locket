# A port that is no number.
{
  hosts.server = {
    platform = "aarch64-linux";
    modules = [
      ../modules/port.nix
    ];
    users = [ "user" ];
  };
}
