#!/usr/bin/env bash

set -o errexit
set -o pipefail
set -o nounset

# Dependency graph:
#   create-kind-cluster --> deploy-metallb
#   create-kind-cluster --> create-local-kind-registry
#   create-local-kind-registry --> push-go-controller-to-local-registry
#   create-local-kind-registry --> push-proxy-to-local-registry
#   build-go-controller-binary --> push-go-controller-to-local-registry
#   build-proxy-binary --> push-proxy-to-local-registry

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
cd "$REPO_ROOT"

TIMINGS_FILE="${REPO_ROOT}/controller/_test/ci-step-timings.log"
CLUSTER_NAME="${CLUSTER_NAME:-kind}"
KIND_NODE_IMAGE="${KIND_NODE_IMAGE:-kindest/node:v1.37.0}"
KIND_REGISTRY_NAME="${KIND_REGISTRY_NAME:-kind-registry}"
KIND_REGISTRY_PORT="${KIND_REGISTRY_PORT:-5000}"
LOCAL_REGISTRY="localhost:${KIND_REGISTRY_PORT}"
TEST_MODE="${TEST_MODE:-"unknown"}"

CONTROLLER_IMAGE="${CONTROLLER_IMAGE:-${LOCAL_REGISTRY}/agentgateway-controller:ci}"
PROXY_IMAGE="${PROXY_IMAGE:-${LOCAL_REGISTRY}/agentgateway-proxy:ci}"

mkdir -p "$(dirname "${TIMINGS_FILE}")"
if [[ "${KIND_ONLY:-}" != "true" ]]; then
  : >"${TIMINGS_FILE}"
fi

get-tag () {
  if [[ -n "${TAG:-""}" ]]
  then
    echo ${TAG}
  else
    echo `date +%s`
  fi
}
export TAG="$(get-tag)"

maybe-prefix () {
  if command -v ts > /dev/null; then
    ts "$1:"
  else
    cat
  fi
}

run_step() {
  local step_name="$1"
  shift

  local start_seconds
  local end_seconds
  local elapsed_seconds
  local rc

  start_seconds="$(date +%s)"
  echo "==> Step started: ${step_name}" >&2

  if "$@" |& maybe-prefix "$step_name"; then
    rc=0
  else
    rc=$?
  fi

  end_seconds="$(date +%s)"
  elapsed_seconds=$((end_seconds - start_seconds))
  printf '%s: %ss\n' "${step_name}" "${elapsed_seconds}" >>"${TIMINGS_FILE}"

  if [[ "${rc}" -ne 0 ]]; then
    echo "Step failed: ${step_name} (exit ${rc})" >&2
  else
    echo "==> Step completed: ${step_name} (${elapsed_seconds}s)" >&2
  fi

  return "${rc}"
}

step_create_kind_cluster() {
  if kind get clusters 2>/dev/null | grep -Fxq "${CLUSTER_NAME}"; then
    echo "kind cluster '${CLUSTER_NAME}' already exists; skipping create" >&2
    return 0
  fi

  cat <<EOF | kind create cluster --name "${CLUSTER_NAME}" --image "${KIND_NODE_IMAGE}" --config=-
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
kubeadmConfigPatches:
  - |
    kind: ClusterConfiguration
    metadata:
      name: config
    controllerManager:
      extraArgs:
        "kube-api-burst": "500"
        "kube-api-qps": "250"
  - |
    kind: KubeProxyConfiguration
    apiVersion: kubeproxy.config.k8s.io/v1alpha1
    iptables:
      minSyncPeriod: 0s
    nftables:
      minSyncPeriod: 0s
networking:
  dnsSearch: []
nodes:
- role: control-plane
  labels:
    topology.kubernetes.io/region: region
    topology.kubernetes.io/zone: zone
EOF
}

step_deploy_metallb() {
  # TODO: deploy metallb after the cluster exists.
  # Good starting point from this repo:
   kubectl apply -f  "${REPO_ROOT}/controller/test/setup/metallb.yaml"
   kubectl wait -n metallb-system pod --timeout=120s -l app=metallb --for=condition=Ready
  if [ -z "${METALLB_IPS4+x}" ]; then
    # Take IPs from the end of the docker kind network subnet to use for MetalLB IPs
    DOCKER_KIND_SUBNET="$(docker inspect kind | jq -r '.[0].IPAM.Config[].Subnet | select(contains(":") | not)')"
    METALLB_IPS4=()
    while read -r ip; do
      METALLB_IPS4+=("$ip")
    done < <(cidr_to_ips "$DOCKER_KIND_SUBNET" | tail -n 100)
    METALLB_IPS6=()
    DOCKER_KIND_SUBNET="$(docker inspect kind | jq -r '.[0].IPAM.Config[].Subnet | select(contains(":"))')"
    if [[ -n "$DOCKER_KIND_SUBNET" ]]; then
      while read -r ip; do
        METALLB_IPS6+=("$ip")
      done < <(cidr_to_ips "$DOCKER_KIND_SUBNET" | tail -n 100)
    fi
  fi

  # Reserve one IP from the far end before building the auto-assigned pool.
  # GatewayStaticAddresses needs this address to remain unused until the test
  # explicitly requests it.
  STATIC_CONFORMANCE_INDEX=$((${#METALLB_IPS4[@]} - 1))
  STATIC_CONFORMANCE_IP="${METALLB_IPS4[$STATIC_CONFORMANCE_INDEX]}"
  unset 'METALLB_IPS4[$STATIC_CONFORMANCE_INDEX]'

  # Give this cluster some auto-assigned IPs, plus one static-only IP that
  # conformance can request without racing parallel LoadBalancer allocations.
  RANGE="["
  POOL_IPS4=("${STATIC_CONFORMANCE_IP}")
  for i in {0..63}; do
    POOL_IPS4+=("${METALLB_IPS4[1]}")
    RANGE+="${METALLB_IPS4[1]},"
    METALLB_IPS4=("${METALLB_IPS4[@]:1}")
    if [[ "${#METALLB_IPS6[@]}" != 0 ]]; then
      RANGE+="${METALLB_IPS6[1]},"
      METALLB_IPS6=("${METALLB_IPS6[@]:1}")
    fi
  done
  RANGE="${RANGE%?}]"

  echo '
apiVersion: metallb.io/v1beta1
kind: IPAddressPool
metadata:
  name: default-pool
  namespace: metallb-system
spec:
  addresses: '"$RANGE"'
---
apiVersion: metallb.io/v1beta1
kind: IPAddressPool
metadata:
  name: static-conformance-pool
  namespace: metallb-system
spec:
  autoAssign: false
  addresses:
  - '"${STATIC_CONFORMANCE_IP}"'
---
apiVersion: metallb.io/v1beta1
kind: L2Advertisement
metadata:
  name: default-l2
  namespace: metallb-system
spec:
  ipAddressPools:
  - default-pool
  - static-conformance-pool
' | kubectl apply -f -

  # Route the MetalLB IPv4 pool directly via the single kind node so recycled
  # LoadBalancer IPs do not stall waiting on L2 ARP re-resolution.
  if [[ "${CI:-}" == "true" ]] && [[ "$(uname -s)" == "Linux" ]] && command -v ip >/dev/null 2>&1; then
    local kind_node_ip
    kind_node_ip="$(docker inspect -f '{{.NetworkSettings.Networks.kind.IPAddress}}' "${CLUSTER_NAME}-control-plane" 2>/dev/null || true)"
    if [[ -n "${kind_node_ip}" ]]; then
      local ip_cmd=(ip)
      if [[ "${EUID}" -ne 0 ]] && sudo -n true 2>/dev/null; then
        ip_cmd=(sudo -n ip)
      fi
      if [[ "${EUID}" -eq 0 ]] || [[ "${ip_cmd[0]}" == "sudo" ]]; then
        echo "Configuring ${#POOL_IPS4[@]} static MetalLB routes via ${kind_node_ip}"
        for cidr in "${POOL_IPS4[@]}"; do
          "${ip_cmd[@]}" route replace "${cidr}" via "${kind_node_ip}"
        done
      else
        echo "Skipping static MetalLB routes (EUID=${EUID}, no passwordless sudo)" >&2
      fi
    fi
  fi
}

function cidr_to_ips() {
    CIDR="$1"
    # cidr_to_ips returns a list of single IPs from a CIDR. We skip 1000 (since they are likely to be allocated
    # already to other services), then pick the next 100.
    python3 - <<EOF
from ipaddress import ip_network, IPv6Network;
from itertools import islice;

net = ip_network('$CIDR')
net_bits = 128 if type(net) == IPv6Network else 32;
net_len = pow(2, net_bits - net.prefixlen)
start, end = int(net_len / 4 * 3), net_len
if net_len > 2000:
  start, end = 1000, 2000

[print(str(ip) + "/" + str(ip.max_prefixlen)) for ip in islice(ip_network('$CIDR').hosts(), start, end)]
EOF
}

function ips_to_cidrs() {
  IP_RANGE_START="$1"
  IP_RANGE_END="$2"
  python3 - <<EOF
from ipaddress import summarize_address_range, IPv4Address
[ print(n.compressed) for n in summarize_address_range(IPv4Address(u'$IP_RANGE_START'), IPv4Address(u'$IP_RANGE_END')) ]
EOF
}

function step_create_local_kind_registry() {
  # create a registry container if it not running already
  running="$(docker inspect -f '{{.State.Running}}' "${KIND_REGISTRY_NAME}" 2>/dev/null || true)"
  if [[ "${running}" != 'true' ]]; then
      docker run \
        -d --restart=always -p "${KIND_REGISTRY_PORT}:5000" --name "${KIND_REGISTRY_NAME}" \
        registry.istio.io/testing/registry:2

    # Allow kind nodes to reach the registry
    docker network connect "kind" "${KIND_REGISTRY_NAME}"
  fi

    KIND_REGISTRY_DIR="/etc/containerd/certs.d/localhost:${KIND_REGISTRY_PORT}"
    for node in $(kind get nodes --name="${CLUSTER_NAME}"); do
      docker exec "${node}" mkdir -p "${KIND_REGISTRY_DIR}"
      cat <<EOF | docker exec -i "${node}" cp /dev/stdin "${KIND_REGISTRY_DIR}/hosts.toml"
[host."http://${KIND_REGISTRY_NAME}:5000"]
EOF
  done
}

function step_build_go_controller_binary() {
  make -C controller agentgateway-controller
}

function step_push_go_controller_to_local_registry() {
  make -C controller agentgateway-controller-docker-local
}

function step_build_proxy_binary() {
   if [[ "$(uname -s)" == "Darwin" ]]; then
      make -C "${REPO_ROOT}" docker-ci IMAGE_TAG="${TAG}"
   else
      (cd "${REPO_ROOT}" && TIMINGS=true DRY_RUN=true ./tools/proxy-dev-build ci)
   fi
}

function step_push_proxy_to_local_registry() {
   if [[ "$(uname -s)" == "Darwin" ]]; then
      docker tag "ghcr.io/agentgateway/agentgateway:${TAG}" "${LOCAL_REGISTRY}/agentgateway:${TAG}"
      docker push "${LOCAL_REGISTRY}/agentgateway:${TAG}"
   else
      (cd "${REPO_ROOT}" && ./tools/proxy-dev-build ci)
   fi

   docker exec "${CLUSTER_NAME}-control-plane" \
     crictl pull "${LOCAL_REGISTRY}/agentgateway:${TAG}"
}

function step_deploy_helm() {
	helm upgrade -i --create-namespace --namespace agentgateway-system agentgateway-crds ./controller/install/helm/agentgateway-crds/
	helm upgrade -i --namespace agentgateway-system agentgateway ./controller/install/helm/agentgateway  \
	  --wait --timeout=5m \
	  --set image.registry=localhost:5000 \
	  --set-string image.tag="${TAG}"\
	   --set controller.image.repository=agentgateway-controller \
	   --set inferenceExtension.enabled=true \
	   "$@"
}
function step_setup_gateway_api() {
	make --no-print-directory -C controller gw-api-crds gie-crds istio-crds
}
function step_preload_images() {(
  if [[ "${TEST_MODE}" == "e2e" ]]; then
    make --no-print-directory -C controller testbox-docker kind-load-testbox &
  fi

  # Skip images built into the kind node, and locally built images which are loaded by other steps.
  local existing
  existing="$(docker exec "${CLUSTER_NAME}-control-plane" ctr --namespace k8s.io images list --quiet)"
  for image in $(grep -vxFf <(echo "${existing}") "${SCRIPT_DIR}/${TEST_MODE}-images.txt" | grep -Ev '^localhost:|/testbox:'); do
    (
      docker image inspect "${image}" &>/dev/null || docker pull "${image}"
      kind load docker-image "${image}" --name "${CLUSTER_NAME}"
    ) &
  done

  for pid in $(jobs -p); do
    wait $pid
  done
)}

function step_warm_test() {
  if [[ "${TEST_MODE}" == "e2e" ]]; then
    CGO_ENABLED=0 go test -trimpath -tags=e2e,agent,disable_pgv -exec=true -toolexec="${REPO_ROOT}/tools/go-compile-without-link" -vet=off ./controller/test/e2e
  elif [[ "${TEST_MODE}" == "conformance" ]]; then
    (cd "${REPO_ROOT}/controller" && CGO_ENABLED=0 go test -mod=mod -tags conformance -exec=true -toolexec="${REPO_ROOT}/tools/go-compile-without-link" -vet=off ./test/conformance/...)
  fi
}

function await() {
  for pid in "$@"; do
    if [[ "$(uname -s)" != "Darwin" ]]; then
      # GNU tail can block on an arbitrary pid without polling.
      tail --pid="$pid" -f /dev/null
      continue
    fi

    while true; do
      if ! state="$(ps -o stat= -p "$pid" 2>/dev/null)"; then
        break
      fi

      # `wait` cannot be used on sibling pids from subshells.
      # Treat zombie processes as completed to avoid hanging forever.
      if [[ "$state" == Z* ]]; then
        break
      fi

      sleep 0.2
    done
  done
}

function cleanup_controller_images() {
  docker image ls --filter "reference=${LOCAL_REGISTRY}/agentgateway-controller:*" --format '{{.Repository}}:{{.Tag}}' |
    xargs -r docker image rm
}

function main() {
  echo "Timings will be written to: ${TIMINGS_FILE}"

  # Run a ~DAG of setup

  run_step "create-kind-cluster" step_create_kind_cluster & PID_KIND=$!
  run_step "build-go-controller-binary" step_build_go_controller_binary & PID_BUILD_CONTROLLER=$!
  run_step "build-proxy-binary" step_build_proxy_binary & PID_BUILD_PROXY=$!
  run_step "warm-helm" helm version & PID_HELM=$!

  (await $PID_BUILD_CONTROLLER && run_step "warm-test" step_warm_test) &

  (await $PID_KIND && run_step "deploy-metallb" step_deploy_metallb) &
  (await $PID_KIND && run_step "create-local-kind-registry" step_create_local_kind_registry) & PID_REGISTRY=$!

  (await $PID_REGISTRY $PID_BUILD_CONTROLLER && run_step "push-go-controller-to-local-registry" step_push_go_controller_to_local_registry) & PID_PUSH_CONTROLLER=$!
  (await $PID_REGISTRY $PID_BUILD_PROXY && run_step "push-proxy-to-local-registry" step_push_proxy_to_local_registry) &

  (await $PID_KIND && run_step "preload-images" step_preload_images) &
  (await $PID_KIND && run_step "deploy-gateway-api" step_setup_gateway_api) & PID_GATEWAY_API=$!
  (await $PID_GATEWAY_API $PID_PUSH_CONTROLLER $PID_HELM && run_step "deploy-helm" step_deploy_helm "$@") &

  # Wait each one, not just a raw `wait`, to ensure we fail on errors
  for pid in $(jobs -p); do
    wait $pid
  done
}

if [[ "${KIND_ONLY:-}" == "true" ]]; then
  run_step "create-kind-cluster" step_create_kind_cluster
else
  trap cleanup_controller_images EXIT
  main "$@"
fi
