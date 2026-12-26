# A Wayland desktop with the terminal foot.
{ pkgs, ... }:
{
  programs.sway.enable = true;
  environment.systemPackages = [ pkgs.foot ];
}
