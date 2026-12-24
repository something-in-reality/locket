# A guest of a Mac. `inputs` are those of locket's flake.
inputs: { imports = [ inputs.hypervisor.nixosModules.guest ]; }
