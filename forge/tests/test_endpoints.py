"""Endpoint validation before any credential access or request."""

import json
import os
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import Mock

import pytest
from persona_support import ENDPOINTS, KEY, key_lookup, offline  # noqa: F401

from sermo_forge.llm.types import api_url
from sermo_forge.persona.endpoint_lock import read_guard
from sermo_forge.persona.endpoints import (
    Endpoints,
    EndpointsError,
    Model,
    Profile,
    Role,
    Roles,
    keychain_account,
    persona_target,
)

URL = "https://llm.example.invalid/v1"
CONFIG = ENDPOINTS.format(wire="responses")


def assert_bound(config, lookup):
    bound = persona_target(config, lookup)
    profile = config.profile(bound.role.profile)
    assert bound.endpoint == profile.bind(bound.role.model, KEY)
    assert not any(hasattr(bound, name) for name in ("profile", "key"))
    assert not any(hasattr(bound.endpoint, name) for name in ("protocol", "base_url", "key"))
    assert KEY not in repr(bound)


@pytest.mark.parametrize("name", ["", " ", "a\t", "a\x00", "a\x80", "(proxy)", " (PrOxY) "])
def test_bad_accounts_never_reach_either_credential_store(name):
    lookup = key_lookup()
    with pytest.raises(EndpointsError):
        persona_target(Endpoints.from_toml(CONFIG.replace('"primary"', json.dumps(name))), lookup)
    with pytest.raises(EndpointsError):
        Profile(name, URL, "chat").bind("m")
    with pytest.raises(EndpointsError):
        keychain_account(name)
    assert not lookup.seen


def test_account_names_cannot_collide_on_case_insensitive_stores():
    with pytest.raises(EndpointsError, match="defined twice"):
        Endpoints((Profile("Main", URL, "chat"), Profile("main", URL, "responses")))


def test_programmatic_roles_require_profiles_but_models_may_be_typed_by_hand():
    role = Role("local", "unlisted")
    roles = Roles(chat=role, persona=role)
    lookup = key_lookup()
    with pytest.raises(EndpointsError, match="not defined"):
        persona_target(Endpoints(roles=roles), lookup)
    assert not lookup.seen
    config = Endpoints((Profile("local", URL, "/v1/responses"),), roles)
    target = persona_target(config, lookup)
    assert target.endpoint.model == "unlisted"
    assert not config.per_request(role)
    assert lookup.seen == [("sermo", "profile.local")]


@pytest.mark.parametrize("url", [
    "", "https://", "https:///path", "ftp://example.invalid", "https://:9000",
    "https://host:abc", "https://host:65536", "https://host:", "https://[::1",
    "https://a^b", "https://a|b", "https://a%40b",
    "https://host/a b", "https://host/a\tb", "https://host/a\\b",
    "https://@example.invalid", f"https://user:{KEY}@example.invalid",
])
def test_invalid_addresses_fail_before_key_lookup_without_echoing_the_address(url):
    lookup = key_lookup()
    with pytest.raises(EndpointsError, match="base_url") as error:
        text = CONFIG.replace(json.dumps(URL), json.dumps(url))
        persona_target(Endpoints.from_toml(text), lookup)
    assert not lookup.seen and KEY not in str(error.value)
    with pytest.raises(EndpointsError, match="base_url"):
        Profile("p", url, "responses")


def test_gateway_query_and_path_survive_routing_but_not_debug_output():
    url = f"http://[::1]:8080/gw/v1/models?token={KEY}"
    profile = Profile("local", url, "chat")
    endpoint = profile.bind("m", KEY)
    assert api_url(profile.base_url, "responses") == url.replace("models", "responses")
    assert KEY not in repr(profile) and KEY not in repr(endpoint)


@pytest.mark.parametrize("data", ["{}", "1", "''", "[1]"])
def test_profile_and_model_require_arrays_of_tables(data):
    for config in (f"profile = {data}", CONFIG.split("[[profile.model]]")[0] + f"model = {data}"):
        with pytest.raises(EndpointsError):
            Endpoints.from_toml(config)


@pytest.mark.parametrize(("key", "bits"), [
    ("context_window", 32), ("cache_min_prefix", 32), ("max_image_bytes", 32),
    ("cache_breakpoints", 8),
])
def test_unsigned_model_fields_match_rust_types(key, bits):
    for value in (0, (1 << bits) - 1):
        config = CONFIG.replace("cache_breakpoints = 0", f"{key} = {value}")
        assert getattr(Endpoints.from_toml(config).profiles[0].models[0], key) == value
    for invalid in ("-1", str(1 << bits), "true", "1.0"):
        with pytest.raises(EndpointsError, match=key):
            Endpoints.from_toml(CONFIG.replace("cache_breakpoints = 0", f"{key} = {invalid}"))


@pytest.mark.parametrize("change", [
    'vision = 1', 'native_tools = "false"', 'price_in = false', 'max_image_bytes = -1',
    '[[profile.model]]\nid = "model-a"',
])
def test_invalid_models_cannot_reach_the_keychain(change):
    lookup = key_lookup()
    with pytest.raises(EndpointsError):
        persona_target(Endpoints.from_toml(CONFIG.replace("[roles]", f"{change}\n[roles]")), lookup)
    assert not lookup.seen


def test_constructor_rejects_duplicate_model_ids_and_invalid_fields():
    with pytest.raises(EndpointsError, match="twice"):
        Profile("local", URL, "responses", (Model("m"), Model("m", vision=False)))
    with pytest.raises(EndpointsError, match="vision"):
        Model("m", vision=1)
    with pytest.raises(EndpointsError, match="max_image_bytes"):
        Model("m", max_image_bytes=1 << 32)


def test_profile_names_allow_spaces_and_the_keychain_hint_quotes_the_account():
    text = CONFIG.replace("primary", "Profile A")
    lookup = key_lookup(None)
    with pytest.raises(EndpointsError) as missing:
        persona_target(Endpoints.from_toml(text), lookup)
    assert lookup.seen[0] == ("sermo", "profile.Profile A")
    assert "-a 'profile.Profile A' -w" in missing.value.hint


def test_malformed_input_and_unknown_keys_do_not_echo_secrets():
    for line in (f'api_key = "{KEY}"', f'api_key = "{KEY}'):
        with pytest.raises(EndpointsError) as error:
            Endpoints.from_toml(CONFIG.replace("forced_tool = true", line))
        assert KEY not in str(error.value)


def test_keychain_falls_back_only_for_an_absent_key_and_does_not_echo_backend_errors():
    endpoints = Endpoints.from_toml(CONFIG)
    lookup = Mock(side_effect=[None, KEY])
    assert_bound(endpoints, lookup)
    assert [call.args for call in lookup.call_args_list] == [
        ("sermo", "profile.primary"), ("dramatis", "profile.primary"),
    ]
    denied = Mock(side_effect=RuntimeError(KEY))
    with pytest.raises(EndpointsError) as error:
        persona_target(endpoints, denied)
    denied.assert_called_once_with("sermo", "profile.primary")
    assert KEY not in str(error.value) and KEY not in error.value.hint


@contextmanager
def _editor(sidecar):
    """A non-blocking exclusive writer overlapping the engine's lock range."""
    with sidecar.open("r+b") as file:
        if os.name == "nt":
            import msvcrt
            msvcrt.locking(file.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


@pytest.fixture
def engine_files(tmp_path):
    path = tmp_path / "endpoints.toml"
    sidecar = tmp_path / "endpoints.toml.lock"
    path.write_text(CONFIG)
    sidecar.touch()
    return path, sidecar


@pytest.mark.parametrize("replacement", [
    CONFIG.replace(URL, f"https://other.invalid/v1?token={KEY}"),
    CONFIG.replace("primary", "secondary"),
    CONFIG.replace("model-a", "model-b"),
])
def test_same_home_reassignment_rejects_stale_selection_before_lookup(engine_files, replacement):
    path, _ = engine_files
    old = Endpoints.load(path)
    part = path.with_suffix(".part")
    part.write_text(replacement)
    part.replace(path)
    lookup = key_lookup()
    with pytest.raises(EndpointsError, match="changed") as error:
        persona_target(old, lookup)
    assert not lookup.seen
    assert KEY not in str(error.value) and KEY not in error.value.hint
    current = Endpoints.load(path)
    assert_bound(current, lookup)


def test_writer_conflict_blocks_file_lookup_only(engine_files, monkeypatch):
    path, sidecar = engine_files
    monkeypatch.setenv("SERMO_HOME", str(path.parent))
    endpoints = Endpoints.load()
    lookup = key_lookup()
    with _editor(sidecar):
        with pytest.raises(EndpointsError, match="busy"):
            persona_target(endpoints, lookup)
        assert not lookup.seen
        assert_bound(Endpoints.from_toml(CONFIG), lookup)
    assert_bound(endpoints, lookup)


def test_file_alias_observes_original_engine_lock(engine_files):
    path, sidecar = engine_files
    alias = path.with_name("alias.toml")
    try:
        alias.symlink_to(path)
    except OSError:
        pytest.skip("symlink creation unavailable")
    endpoints = Endpoints.load(alias)
    lookup = key_lookup()
    with _editor(sidecar), pytest.raises(EndpointsError, match="busy"):
        persona_target(endpoints, lookup)
    assert not lookup.seen
    assert_bound(endpoints, lookup)
    assert not alias.with_suffix(".toml.lock").exists()


def test_shared_guard_covers_both_lookups_and_releases_on_error(engine_files):
    path, sidecar = engine_files
    endpoints = Endpoints.load(path)
    seen = []

    def lookup(service, account):
        with pytest.raises(OSError), _editor(sidecar):
            pytest.fail("an editor acquired a lock during key lookup")
        seen.append(service)
        return None if service == "sermo" else KEY

    # Both readers can proceed simultaneously.
    with read_guard(path):
        assert_bound(endpoints, key_lookup())
    assert_bound(endpoints, lookup)
    assert seen == ["sermo", "dramatis"]
    with pytest.raises(EndpointsError, match="keychain"):
        persona_target(endpoints, Mock(side_effect=OSError(KEY)))
    with _editor(sidecar):
        pass


def test_standalone_read_only_source_uses_original_directory_without_creating_files(
        tmp_path, monkeypatch):
    path = tmp_path / "snapshot.toml"
    path.write_text(CONFIG)
    monkeypatch.chdir(tmp_path)
    endpoints = Endpoints.load(Path(path.name))
    monkeypatch.chdir(tmp_path.parent)
    path.chmod(0o444)
    try:
        tmp_path.chmod(0o555)
        assert_bound(endpoints, key_lookup())
        assert list(tmp_path.iterdir()) == [path]
    finally:
        tmp_path.chmod(0o700)
        path.chmod(0o600)


def test_first_engine_starting_during_standalone_lookup_discards_key(tmp_path):
    path = tmp_path / "endpoints.toml"
    path.write_text(CONFIG)
    endpoints = Endpoints.load(path)

    def lookup(service, account):
        (tmp_path / "endpoints.toml.lock").touch()
        return KEY

    with pytest.raises(EndpointsError, match="changed"):
        persona_target(endpoints, lookup)
    assert_bound(endpoints, key_lookup())


def test_noncooperating_edit_during_key_lookup_discards_key(engine_files):
    path, _ = engine_files
    endpoints = Endpoints.load(path)

    def lookup(service, account):
        path.write_text(CONFIG.replace(URL, "https://other.invalid"))
        return KEY

    with pytest.raises(EndpointsError, match="changed"):
        persona_target(endpoints, lookup)
