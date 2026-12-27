"""The heat chart's render criteria (background plan, stage H4).

`plans/the-background-modules.md` § H4 in yadgarhq/docs holds nine Given/Then
criteria. The schema ranges and the constants the render checks pin are held
by `tests/chart.rs`, which needs no helm. Every criterion that needs a render
is here, because CI's `cargo test` job carries no helm.

Each test renders `chart/` with `helm template`, over `chart/ci/values.yaml`
(the CI override that sets every REQUIRED knob) unless it states otherwise.
"""

from __future__ import annotations

import re
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[2]
CHART = ROOT / "chart"
CI_VALUES = CHART / "ci" / "values.yaml"
CERT_MANAGER = "cert-manager.io/v1"

# The workload kinds a heat render must never hold: D68 ("jobs get no HPA")
# and ADR-1722 BGQ9 ("never a CronJob or an Argo sync Job").
FORBIDDEN_WORKLOADS = {
    "HorizontalPodAutoscaler",
    "ScaledObject",
    "ScaledJob",
    "CronJob",
    "Job",
}
# OR2 (a): the lease lives in heat-db, so the chart holds no RBAC and no Lease.
FORBIDDEN_RBAC = {"Role", "RoleBinding", "ClusterRole", "ClusterRoleBinding", "Lease"}

# The two ports a heat pod opens: gRPC health on LISTEN, and metrics.
HEALTH_PORT = 50052
METRICS_PORT = 9090


def helm(*args: str, ci: bool = True) -> subprocess.CompletedProcess[str]:
    command = ["helm", "template", "heat", str(CHART)]
    if ci:
        command += ["-f", str(CI_VALUES)]
    command += list(args)
    return subprocess.run(command, capture_output=True, text=True, check=False)


def render(*args: str, ci: bool = True) -> list[dict]:
    result = helm(*args, ci=ci)
    assert result.returncode == 0, result.stderr
    return [doc for doc in yaml.safe_load_all(result.stdout) if doc]


def refused(*args: str, ci: bool = True) -> str:
    result = helm(*args, ci=ci)
    assert result.returncode != 0, "the render must be refused, and it rendered"
    return result.stderr


def kinds(docs: list[dict]) -> list[str]:
    return [doc["kind"] for doc in docs]


def one(docs: list[dict], kind: str) -> dict:
    found = [doc for doc in docs if doc["kind"] == kind]
    assert len(found) == 1, f"expected one {kind}, found {len(found)}"
    return found[0]


def container(docs: list[dict]) -> dict:
    spec = one(docs, "Deployment")["spec"]["template"]["spec"]
    assert len(spec["containers"]) == 1
    return spec["containers"][0]


def env(docs: list[dict]) -> dict[str, dict]:
    return {entry["name"]: entry for entry in container(docs)["env"]}


def value(docs: list[dict], name: str) -> str:
    entry = env(docs)[name]
    assert "value" in entry, f"{name} must carry a value: {entry}"
    return entry["value"]


# Render variants that turn on every optional object the chart has, so a
# forbidden kind behind a toggle still shows up.
EVERY_TOGGLE = [
    "--set",
    "networkPolicy.enabled=true",
    "--set",
    "networkPolicy.scrapeFrom.namespace=observability",
    "--set",
    "clientCertificate.create=true",
    "--set",
    "clientCertificate.issuerRef.name=yadgar-internal-ca",
    "--api-versions",
    CERT_MANAGER,
    "--api-versions",
    "keda.sh/v1alpha1",
    "--api-versions",
    "autoscaling/v2",
]


# Criterion 1: the schema. `decay.factor` is REQUIRED with no default; every
# other heat knob is DEFAULT-OK with the Knobs table's value and range.


@pytest.mark.parametrize("decay", [None, {}])
def test_a_render_without_decay_factor_fails_naming_it(tmp_path: Path, decay: dict | None) -> None:
    # Every other REQUIRED knob is set as the CI values set it; only the factor
    # is absent: no `decay` block (the template's `required`), or an empty one
    # (the schema's `required`). A file, not `--set decay.factor=null`: helm 4
    # keeps the null and refuses its type, which passes with no gate at all.
    values = yaml.safe_load(CI_VALUES.read_text())
    del values["decay"]
    if decay is not None:
        values["decay"] = decay
    without = tmp_path / "without-factor.yaml"
    without.write_text(yaml.safe_dump(values))
    stderr = refused("-f", str(without), ci=False)
    assert "decay" in stderr and "factor" in stderr, stderr
    assert "enabled" not in stderr and "clientAuth" not in stderr, stderr


def test_a_render_with_decay_factor_and_the_switches_renders() -> None:
    docs = render()
    assert value(docs, "DECAY_FACTOR") == "0.988"


@pytest.mark.parametrize(
    "key, bad",
    [
        ("decay.factor", "0"),
        ("decay.factor", "1"),
        ("decay.factor", "1.5"),
        ("memory.port", "0"),
        ("memory.port", "65536"),
        ("memory.requestTimeoutSeconds", "13"),
        ("memory.requestTimeoutSeconds", "60"),
        ("schedule.hourUtc", "-1"),
        ("schedule.hourUtc", "24"),
        ("batch.size", "0"),
        ("batch.size", "1001"),
        ("lease.ttlSeconds", "29"),
        ("lease.ttlSeconds", "3601"),
        ("heatDb.port", "0"),
        ("heatDb.port", "65536"),
        ("heatDb.requestTimeoutSeconds", "13"),
        ("heatDb.requestTimeoutSeconds", "60"),
    ],
)
def test_a_value_out_of_range_fails_naming_the_knob(key: str, bad: str) -> None:
    # --set-json, so a number arrives as a number on helm 3 and helm 4 alike;
    # --set turns 1.5 into a string on helm 4, which fails for another reason.
    stderr = refused("--set-json", f"{key}={bad}")
    assert "got string" not in stderr, stderr
    leaf = key.split(".")[-1]
    assert leaf in stderr, f"the refusal must name {key}: {stderr}"


def test_the_default_ok_knobs_render_the_knobs_table_values() -> None:
    docs = render()
    assert value(docs, "MEMORY_HOST") == "memory"
    assert value(docs, "MEMORY_PORT") == "50052"
    assert value(docs, "MEMORY_REQUEST_TIMEOUT_SECONDS") == "14"
    assert value(docs, "SCHEDULE_HOUR_UTC") == "2"
    assert value(docs, "BATCH_SIZE") == "500"
    assert value(docs, "LEASE_SECONDS") == "120"


# Criterion 2: each knob's env from its chart value, replicas 2, and no
# HPA, ScaledObject, ScaledJob, CronJob or Job.


def test_each_knob_env_follows_its_chart_value() -> None:
    docs = render(
        "--set",
        "memory.host=memory.other",
        "--set",
        "memory.port=51000",
        "--set",
        "memory.requestTimeoutSeconds=20",
        "--set-json",
        "decay.factor=0.9",
        "--set",
        "schedule.hourUtc=5",
        "--set",
        "batch.size=250",
        "--set",
        "lease.ttlSeconds=600",
    )
    assert value(docs, "MEMORY_HOST") == "memory.other"
    assert value(docs, "MEMORY_PORT") == "51000"
    assert value(docs, "MEMORY_REQUEST_TIMEOUT_SECONDS") == "20"
    assert value(docs, "DECAY_FACTOR") == "0.9"
    assert value(docs, "SCHEDULE_HOUR_UTC") == "5"
    assert value(docs, "BATCH_SIZE") == "250"
    assert value(docs, "LEASE_SECONDS") == "600"


def test_a_large_integer_renders_as_digits(tmp_path: Path) -> None:
    # A values file decodes numbers as float64, and `quote` would print
    # 1000000 as "1e+06", which the binary cannot parse (yaadgaar 1351).
    override = tmp_path / "large.yaml"
    override.write_text("lease:\n  ttlSeconds: 3600\nbatch:\n  size: 1000\n")
    docs = render("-f", str(override))
    assert value(docs, "LEASE_SECONDS") == "3600"
    assert value(docs, "BATCH_SIZE") == "1000"


def test_the_deployment_runs_two_replicas() -> None:
    assert one(render(), "Deployment")["spec"]["replicas"] == 2


@pytest.mark.parametrize("extra", [[], EVERY_TOGGLE])
def test_no_render_holds_an_autoscaler_or_a_job(extra: list[str]) -> None:
    found = FORBIDDEN_WORKLOADS & set(kinds(render(*extra)))
    assert not found, f"a heat render must hold none of {sorted(found)}"


def test_no_template_declares_an_autoscaler_or_a_job() -> None:
    # A forbidden kind behind a toggle no test sets would pass the render
    # tests above, so the template text is read too.
    declared = set()
    for path in (CHART / "templates").iterdir():
        for match in re.finditer(r"^kind:\s*(\S+)", path.read_text(), re.MULTILINE):
            declared.add(match.group(1))
    assert not (FORBIDDEN_WORKLOADS | FORBIDDEN_RBAC) & declared, declared


# Criterion 3: the transport keys, as task's chart renders them.


def test_the_deployment_sets_each_transport_key() -> None:
    docs = render(
        "--set",
        "tls.clientAuth=required",
        "--set",
        "tls.clientCaSecret=heat-client-ca",
        "--set",
        "tls.clientCaSecretKey=ca.crt",
        "--set",
        "memory.tls.domain=memory.yadgar",
    )
    names = env(docs)
    for name in [
        "LISTEN",
        "METRICS_LISTEN",
        "LISTEN_TLS_ENABLED",
        "LISTEN_TLS_CERT_FILE",
        "LISTEN_TLS_KEY_FILE",
        "LISTEN_TLS_CLIENT_AUTH",
        "LISTEN_TLS_CLIENT_CA_FILE",
        "LISTEN_MAX_CONCURRENT_STREAMS",
        "LISTEN_KEEPALIVE_INTERVAL_SECS",
        "LISTEN_KEEPALIVE_TIMEOUT_SECS",
        "LISTEN_MAX_HEADER_LIST_BYTES",
        "LISTEN_MAX_CONNECTION_AGE_SECS",
        "MEMORY_TLS_ENABLED",
        "MEMORY_TLS_CA_FILE",
        "MEMORY_TLS_DOMAIN",
        "MEMORY_TLS_CLIENT_CERT_FILE",
        "MEMORY_TLS_CLIENT_KEY_FILE",
    ]:
        assert name in names, f"the Deployment must set {name}"


def test_the_listen_port_is_the_container_port_50052() -> None:
    docs = render()
    port = int(value(docs, "LISTEN").rsplit(":", 1)[1])
    ports = container(docs)["ports"]
    assert port == HEALTH_PORT
    assert HEALTH_PORT in [p["containerPort"] for p in ports]
    assert int(value(docs, "METRICS_LISTEN").rsplit(":", 1)[1]) == METRICS_PORT


def test_the_pod_mounts_shared_yaml() -> None:
    docs = render()
    mounts = {m["name"]: m for m in container(docs)["volumeMounts"]}
    assert mounts["config-shared"]["mountPath"] == "/etc/yadgar/config/shared"
    volumes = one(docs, "Deployment")["spec"]["template"]["spec"]["volumes"]
    shared = next(v for v in volumes if v["name"] == "config-shared")
    assert shared["configMap"]["name"] == "shared"


def test_every_switch_without_a_default_is_refused_when_absent() -> None:
    # tls.enabled, tls.clientAuth, memory.tls.enabled, heatDb.enabled and
    # heatDb.tls.enabled carry no default (ADR-0845, ADR-0854): a render that
    # sets only decay.factor must be refused.
    stderr = refused("--set", "decay.factor=0.988", ci=False)
    assert "enabled" in stderr or "clientAuth" in stderr, stderr


def test_values_yaml_holds_no_key_for_a_required_knob() -> None:
    # ADR-1143 6(b): a schema-required key carries no default.
    values = yaml.safe_load((CHART / "values.yaml").read_text())
    assert "decay" not in values
    assert "enabled" not in values["tls"] and "clientAuth" not in values["tls"]
    assert "enabled" not in values["memory"]["tls"]
    assert "enabled" not in values["heatDb"]
    assert "enabled" not in values["heatDb"]["tls"]


def test_each_tls_dial_presents_a_client_leaf_by_default() -> None:
    # heat refuses its boot with an upstream's TLS on and no client leaf (H1),
    # so the default render must name one for each upstream.
    names = env(render())
    for prefix in ["MEMORY", "HEAT_DB"]:
        assert f"{prefix}_TLS_CLIENT_CERT_FILE" in names, prefix
        assert f"{prefix}_TLS_CLIENT_KEY_FILE" in names, prefix


@pytest.mark.parametrize("key", ["memory.tls.clientCertSecret", "heatDb.tls.clientCertSecret"])
def test_tls_on_with_no_client_leaf_is_refused(key: str) -> None:
    stderr = refused("--set", f"{key}=")
    assert key in stderr, stderr


def test_no_client_leaf_is_fine_with_tls_off() -> None:
    render(
        "--set",
        "memory.tls.enabled=false",
        "--set",
        "memory.tls.clientCertSecret=",
        "--set",
        "heatDb.tls.enabled=false",
        "--set",
        "heatDb.tls.clientCertSecret=",
    )


# Criterion 4: one PodDisruptionBudget, maxUnavailable 1, no minAvailable.


def test_one_pdb_selects_heat_with_max_unavailable_one() -> None:
    docs = render()
    pdb = one(docs, "PodDisruptionBudget")["spec"]
    assert pdb["maxUnavailable"] == 1
    assert "minAvailable" not in pdb
    labels = one(docs, "Deployment")["spec"]["template"]["metadata"]["labels"]
    for key, label in pdb["selector"]["matchLabels"].items():
        assert labels[key] == label


# Criterion 5: the client Certificate's common name is heat-caller.


def test_the_client_certificate_is_heat_caller() -> None:
    docs = render(*EVERY_TOGGLE)
    certificate = one(docs, "Certificate")["spec"]
    assert certificate["commonName"] == "heat-caller"
    assert len(certificate["commonName"]) <= 64
    assert set(certificate["usages"]) == {"client auth", "digital signature"}


def test_the_certificate_needs_cert_manager_and_is_off_by_default() -> None:
    assert "Certificate" not in kinds(render())
    stderr = refused(
        "--set",
        "clientCertificate.create=true",
        "--set",
        "clientCertificate.issuerRef.name=yadgar-internal-ca",
    )
    assert CERT_MANAGER in stderr, stderr


# Criterion 6: ingress only to the health and metrics ports, no gRPC clients.


def test_the_policy_admits_ingress_only_to_health_and_metrics() -> None:
    docs = render(*EVERY_TOGGLE)
    policy = one(docs, "NetworkPolicy")["spec"]
    assert policy["policyTypes"] == ["Ingress"]
    assert "egress" not in policy
    for rule in policy.get("ingress", []):
        assert rule.get("from"), f"a rule with no `from` admits every source: {rule}"
        for port in rule["ports"]:
            assert port["port"] in {HEALTH_PORT, METRICS_PORT}, rule


def test_the_policy_admits_no_grpc_client() -> None:
    docs = render(*EVERY_TOGGLE)
    policy = one(docs, "NetworkPolicy")["spec"]
    for rule in policy.get("ingress", []):
        for peer in rule["from"]:
            assert "podSelector" not in peer, f"heat has no gRPC clients: {rule}"


def test_the_chart_s_clients_list_is_empty_and_stays_empty() -> None:
    values = yaml.safe_load((CHART / "values.yaml").read_text())
    assert values["networkPolicy"]["clients"] == []
    stderr = refused(
        "--set", "networkPolicy.enabled=true", "--set", "networkPolicy.clients={gateway}"
    )
    assert "networkPolicy.clients" in stderr, stderr


# Criterion 7: OR2 (a), the heat-db connection knobs, and no RBAC or Lease.


def test_the_heat_db_knobs_render_when_enabled() -> None:
    docs = render()
    assert value(docs, "HEAT_DB_ENABLED") == "1"
    assert value(docs, "HEAT_DB_HOST") == "heat-db"
    assert value(docs, "HEAT_DB_PORT") == "50051"
    assert value(docs, "HEAT_DB_REQUEST_TIMEOUT_SECONDS") == "14"
    assert value(docs, "HEAT_DB_TLS_ENABLED") == "1"
    holder = env(docs)["HEAT_DB_HOLDER"]
    assert holder["valueFrom"]["fieldRef"]["fieldPath"] == "metadata.name"
    for name in [
        "HEAT_DB_TLS_CA_FILE",
        "HEAT_DB_TLS_CLIENT_CERT_FILE",
        "HEAT_DB_TLS_CLIENT_KEY_FILE",
    ]:
        assert name in env(docs), name


def test_heat_db_off_renders_only_the_switch() -> None:
    docs = render("--set", "heatDb.enabled=false")
    names = env(docs)
    assert value(docs, "HEAT_DB_ENABLED") == "0"
    assert not [n for n in names if n.startswith("HEAT_DB_") and n != "HEAT_DB_ENABLED"]


@pytest.mark.parametrize("extra", [[], EVERY_TOGGLE])
def test_no_render_holds_rbac_or_a_lease(extra: list[str]) -> None:
    found = FORBIDDEN_RBAC & set(kinds(render(*extra)))
    assert not found, found


# Criterion 8: automountServiceAccountToken false on both objects.


def test_the_service_account_token_is_never_mounted() -> None:
    docs = render()
    assert one(docs, "ServiceAccount")["automountServiceAccountToken"] is False
    pod = one(docs, "Deployment")["spec"]["template"]["spec"]
    assert pod["automountServiceAccountToken"] is False
    assert pod["serviceAccountName"] == "heat"


# Criterion 9 is `helm lint` on chart/ci/values.yaml, plus this suite.


def test_helm_lint_passes_on_the_ci_values() -> None:
    result = subprocess.run(
        ["helm", "lint", "--strict", str(CHART), "-f", str(CI_VALUES)],
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 0, result.stdout + result.stderr


# #1044's added duties: the grace period covers the drain and the release,
# and the two timing bounds of #1272 are render checks.


def test_the_grace_period_covers_the_drain_and_the_release() -> None:
    docs = render()
    pod = one(docs, "Deployment")["spec"]["template"]["spec"]
    # 5 (preStop) + 25 (DRAIN_BUDGET) + 5 (exit margin) + 14 (heat-db timeout).
    assert pod["terminationGracePeriodSeconds"] == 49


@pytest.mark.parametrize(
    "args",
    [
        ["--set", "terminationGracePeriodSeconds=48"],
        ["--set", "terminationGracePeriodSeconds=0"],
        ["--set", "terminationGracePeriodSeconds=null"],
        ["--set", "heatDb.requestTimeoutSeconds=30"],
        ["--set", "preStopSleepSeconds=10"],
    ],
)
def test_a_grace_period_too_short_is_refused(args: list[str]) -> None:
    stderr = refused(*args)
    assert "terminationGracePeriodSeconds" in stderr, stderr


def test_the_memory_timeout_must_be_below_half_the_lease() -> None:
    stderr = refused("--set", "lease.ttlSeconds=40", "--set", "memory.requestTimeoutSeconds=20")
    assert "memory.requestTimeoutSeconds" in stderr and "lease.ttlSeconds" in stderr, stderr
    # Exactly half is refused: the bound is strict.
    refused("--set", "lease.ttlSeconds=56", "--set", "memory.requestTimeoutSeconds=28")
    render("--set", "lease.ttlSeconds=57", "--set", "memory.requestTimeoutSeconds=28")


def test_the_tick_and_the_heat_db_timeout_must_be_below_the_lease() -> None:
    stderr = refused("--set", "lease.ttlSeconds=34")
    assert "heatDb.requestTimeoutSeconds" in stderr and "lease.ttlSeconds" in stderr, stderr
    render("--set", "lease.ttlSeconds=35")
    # With heat-db off there is no idle-holder renew, so only the half bound applies.
    render("--set", "lease.ttlSeconds=30", "--set", "heatDb.enabled=false")
