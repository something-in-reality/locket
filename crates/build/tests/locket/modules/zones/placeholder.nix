# A part of the module `zones`, stating a record of the locket's own.
{
  locket.dns."example.com" = [
    {
      type = "AAAA";
      content = "100::";
      proxied = true;
    }
  ];
}
