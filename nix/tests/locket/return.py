import json


def emails():
    """Returns the emails that the service has received."""
    return internet.succeed("cat /tmp/emails").splitlines()


with subtest("a host that can't boot its new system returns to the previous one"):
    commit("panic")
    printed = locket("deploy")
    assert re.search(r"workstation +switched", printed), printed
    workstation.shutdown()
    workstation.start()
    workstation.wait_for_shutdown(long)
    start(workstation)
    wait_for("switched@1/workstation .*number: 2, outcome: came-back")
    assert outcomes("workstation") == [("1", "switched"), ("2", "switched"), ("2", "came-back")]

with subtest("the app `alerts` sends one email"):
    wait_for("answer@1/alerts/resend/workstation .*status: 200")
    assert "request@1" not in locket("log")
    assert len(emails()) == 1
    email = json.loads(emails()[0])
    assert email["body"]["to"] == "alice@example.org"
    assert email["headers"]["authorization"] == "Bearer token"

with subtest("the log host does not send it again after a start"):
    server.succeed("systemctl restart locketd")
    wait_for("answer@1/alerts/resend/workstation")
    internet.sleep(duration=dt.timedelta(seconds=20))
    assert len(emails()) == 1
