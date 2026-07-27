{
  nixos =
    { lib, config, ... }:
    {
      options.settings.editor.program = lib.mkOption { type = lib.types.str; };
      config.environment.variables.EDITOR = config.settings.editor.program;
    };
}
