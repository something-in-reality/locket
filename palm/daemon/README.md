# 012-palm-daemon

The pull daemon (the `012-palm-daemon` binary): consumes deploy instructions from the log, converges the
local system, publishes the outcome. On the builder host it also turns Build instructions into closures
pushed to the cache. `--enroll` runs only inside the installer image — the seed never comes here.
