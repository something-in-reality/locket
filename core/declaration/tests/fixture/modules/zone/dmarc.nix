# What the locket requires beside its hosts: a DMARC record of its domain.
{
  locket = {
    locket.requires.records = [
      {
        name = "_dmarc.example.com";
        type = "TXT";
        value = "v=DMARC1; p=reject";
      }
    ];
  };
}
