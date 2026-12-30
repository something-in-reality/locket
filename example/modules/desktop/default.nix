# A Wayland desktop with the terminal foot.
{ pkgs, ... }:
{
  programs.sway.enable = true;
  services.locket.state = [
    "~/documents"
    "~/.config/locket"
  ];
  environment.systemPackages = [ pkgs.foot ];
}
