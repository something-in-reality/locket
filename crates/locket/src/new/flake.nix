{
  inputs.locket.url = "github:something-in-reality/locket/0.6";

  outputs =
    inputs:
    inputs.locket.lib.mkFlake { inherit inputs; } {
      log = {
        hosts = [ "laptop" ];
        storage = "file:///var/lib/locket/log";
      };

      hosts.laptop = {
        platform = "aarch64-linux";
        users = [ "alice" ];
        modules = [
          "base"
          "laptop"
        ];
      };
    };
}
