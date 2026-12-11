# Mail's policy records: SPF on `mail.example.org`, which `server` serves, and DMARC on
# `_dmarc.example.org`, a name with records alone.
{
  nixos.locket.hostnames = {
    "mail.example.org".records = [
      {
        type = "TXT";
        value = "v=spf1 mx -all";
      }
    ];
    "_dmarc.example.org".records = [
      {
        type = "TXT";
        value = "v=DMARC1; p=reject";
      }
    ];
  };
}
