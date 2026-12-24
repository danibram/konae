using Workerd = import "/workerd/workerd.capnp";
const config :Workerd.Config = (
  services = [(name = "main", worker = (modules = [(name = "worker", esModule = embed "workerd.bundle.mjs")], compatibilityDate = "2026-12-01"))],
  sockets = [(name = "http", http = (), service = "main")]
);
