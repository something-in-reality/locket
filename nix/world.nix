# The interfaces that the world of the file `path`, a component's `world.wit`, imports and exports. Each is
# named in full or, where it is of the file's own package, by its name in it; any other item is refused. A
# world that it includes is one of the packages of core/locket/wit/deps. The flake of an app or a provider
# reads its world with the locket that it locks, so the versions are those that its component is built with.
lib: path:
let
  # The text without its comments.
  bare =
    text:
    lib.concatStrings (
      lib.filter lib.isString (builtins.split "//[^\n]*|/[*]([^*]|[*]+[^*/])*[*]+/" text)
    );

  # What each statement of `text` that begins with `keyword` names. A statement ends with `;`, or with the brace of
  # what it opens.
  said =
    keyword: text:
    let
      parts = builtins.split "([;{}])" text;
      ends = lib.imap0 (at: part: {
        inherit part;
        end = lib.elemAt (parts ++ [ [ "" ] ]) (at + 1);
      }) parts;
      begins =
        it:
        lib.isString it.part && builtins.match "(.*[[:space:])])?${keyword}[[:space:]].*" it.part != null;
      name =
        it:
        let
          matched = builtins.match "(.*[[:space:])])?${keyword}[[:space:]]+([a-zA-Z0-9:/@.%+-]+)[[:space:]]*" it.part;
        in
        if matched == null || it.end != [ ";" ] then
          throw "`${toString path}`: `${lib.trim it.part}${lib.head it.end}` is not `${keyword} <interface>;`"
        else
          lib.last matched;
    in
    map name (lib.filter begins ends);

  # What the world of the file `text`, whose statements are `body`, imports and exports.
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
      text = bare (builtins.readFile (../core/locket/wit/deps + "/${lib.head parts}.wit"));
      after = lib.last (lib.splitString "\nworld ${lib.last parts} {" text);
    in
    read text (lib.head (lib.splitString "\n}" after));

  text = bare (builtins.readFile path);
in
read text text
