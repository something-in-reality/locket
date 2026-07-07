# The cluster services' well-known loopback addresses — constants of the
# system, not knobs (event_log::LOCAL is the log's Rust half). Hosts are
# distinguished by mesh endpoint, never by port.
{
  log = "127.0.0.1:8012";
  cache = "127.0.0.1:8090";
  database = "127.0.0.1:5432";
}
