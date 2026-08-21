# The object service: the cluster's blobs on the hosts the cluster names. The
# store itself is the daemon's, since every host holds one and substitutes
# through it, so this module runs no unit of its own. What belongs to the
# service alone is retention: an object host keeps an unrooted blob for a
# window, where every other host keeps what the deploys root. That is a rule, so
# it has no option; the window is a policy, so it has exactly one. The composer
# selects this module for the hosts running the service, so it carries no guard
# asking whether it is one.
{ lib, ... }:
{
  options.belmont.object.grace-days = lib.mkOption {
    type = lib.types.ints.unsigned;
    example = 30;
    description = ''
      How long an unrooted blob survives past the record that unrooted it.
      `object::Retention::GraceDays` in its other expression, one directory
      away; the daemon hands it to the store as its retention. There is no
      default: an `mkOption` without one is a required argument, so the cluster
      cannot launder the declaration.
    '';
  };

  # Closures by hash: bytes no host can fetch back once they are collected,
  # and an object host is where they last. `object::STATE` in its other
  # expression. Under `config`, which is what a module declaring `options`
  # takes.
  config.belmont.persist = [ "/var/lib/belmont-object" ];
}
