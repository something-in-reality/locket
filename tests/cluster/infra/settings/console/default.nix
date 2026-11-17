# The test's debugging console: root's shell on every getty, the serial console among them.
{ nixos.services.getty.autologinUser = "root"; }
