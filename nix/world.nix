# The interfaces that the world of the file `path`, a component's `world.wit`, imports and exports. Each is on a line
# of its own, by its full name or, where it is of the file's own package, by its name in it. A world that it includes
# is one of the packages of core/locket/wit/deps.
lib: path:
let
  # What stands between `keyword` and `;` on each line of `text` that begins with it.
  said =
    keyword: text:
    let
      begins = line: builtins.match "[[:space:]]*${keyword}[[:space:]].*" line != null;
      name =
        line:
        let
          matched = builtins.match "[[:space:]]*${keyword}[[:space:]]+([^;[:space:]]+);.*" line;
        in
        if matched == null then
          throw "`${toString path}`: `${lib.trim line}` is not `${keyword} <interface>;`"
        else
          lib.head matched;
    in
    map name (lib.filter begins (lib.splitString "\n" text));

  # What the world of the file `text`, whose lines are `body`, imports and exports.
  read =
    text: body:
    let
      package = lib.splitString "@" (lib.head (said "package" text));
      full =
        name:
        if lib.hasInfix ":" name then
          name
        else
          lib.concatStringsSep "@" ([ "${lib.head package}/${name}" ] ++ lib.tail package);
      worlds = map (name: included (full name)) (said "include" body);
      interfaces =
        kind: keyword:
        lib.unique (lib.concatMap (world: world.${kind}) worlds ++ map full (said keyword body));
    in
    {
      imports = interfaces "imports" "import";
      exports = interfaces "exports" "export";
    };

  # What the world `name` of one of locket's packages imports and exports.
  included =
    name:
    let
      parts = builtins.match "[^:]+:([^/]+)/([^@]+)@.*" name;
      text = builtins.readFile (../core/locket/wit/deps + "/${lib.head parts}.wit");
      after = lib.last (lib.splitString "\nworld ${lib.last parts} {" text);
    in
    read text (lib.head (lib.splitString "\n}" after));

  text = builtins.readFile path;
in
read text text
