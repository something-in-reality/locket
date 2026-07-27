# The cluster services' loopback addresses — constants of the system, not
# knobs (event_log::LOCAL and member::store::cache::ADDR are the log's and the
# substituter's Rust halves). Each is only the at-home bridge target: dialed on
# the serving host, never across it — every other member speaks the service's
# ALPN over the mesh.
{
  log = "127.0.0.1:8012";
  database = "127.0.0.1:5432";
  substituter = "127.0.0.1:8090";
}
