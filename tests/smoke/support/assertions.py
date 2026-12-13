from support import app
from support.fixtures import HOST


def assert_page(port):
    page, _ = app.app_request(port, HOST, "/")
    assert b"<main>startup_idle_alpha</main>" in page, "The published page changed"


def entries(port, session):
    return app.runtime_call(port, HOST, session, "entries.mine", {})


def assert_signed_out(port, host, session):
    try:
        app.runtime_call(port, host, session, "entries.mine", {})
    except AssertionError as error:
        assert "authentication-required" in str(error), error
    else:
        raise AssertionError("Crash recovery accepted a pre-crash session")
