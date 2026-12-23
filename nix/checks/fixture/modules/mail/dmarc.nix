# Mail's policy records: SPF on `mail.example.org`, which `server` serves, and DMARC on
# `_dmarc.example.org`, a name with records alone.
{
  locket.records = {
    "mail.example.org".TXT = [ "v=spf1 mx -all" ];
    "_dmarc.example.org".TXT = [ "v=DMARC1; p=reject" ];
  };
}
