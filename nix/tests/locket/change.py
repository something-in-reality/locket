with subtest("everything continues after a reboot of the log host"):
    comment("Welcome!")
    server.shutdown()
    start(server)
    server.wait_until_succeeds("curl -sSf -H 'Host: example.org' http://127.0.0.1/hello", timeout=long)
    comment("Again")
    assert request() == "Alice: Welcome!\nAlice: Again\n200"

with subtest("an app that is no longer declared is removed"):
    commit("withoutComments")
    # The records of the mail server follow, as the locket has no provider for them.
    records = r"(  \S+ (A|AAAA|MX) \S+\n)+"
    printed = locket("diff")
    assert re.fullmatch("- comments\n" + records, printed), printed
    printed = locket("deploy")
    assert re.fullmatch(r"deployment 2\n" + records + r"( +(server|workstation) +switched +\d+ s\n){2}", printed), printed
    assert request() == "404"
    assert "handled@1/comments" not in locket("log")
    for name in hosts:
        assert outcomes(name) == [("1", "switched"), ("2", "switched")], outcomes(name)
