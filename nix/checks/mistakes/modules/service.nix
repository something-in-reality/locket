# A service that loads the sealed file of the module `one`.
{
  systemd.services.mail.serviceConfig.LoadCredential = "key:/run/secrets/key";
}
