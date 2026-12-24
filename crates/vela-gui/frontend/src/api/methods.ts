export const RPC = {
  HEALTH: "system.health",
  VERSION: "system.version",
  DIAGNOSE: "system.diagnose",

  HOST_LIST: "host.list",
  HOST_GET: "host.get",
  HOST_CREATE: "host.create",
  HOST_UPDATE: "host.update",
  HOST_DELETE: "host.delete",
  HOST_TEST_CONNECTION: "host.test_connection",
  HOST_EXPORT: "host.export",
  HOST_IMPORT: "host.import",

  GROUP_LIST: "group.list",
  GROUP_CREATE: "group.create",
  GROUP_UPDATE: "group.update",
  GROUP_DELETE: "group.delete",

  CREDENTIAL_STATUS: "credential.status",
  CREDENTIAL_LIST: "credential.list",
  CREDENTIAL_IMPORT: "credential.import",
  CREDENTIAL_UPDATE: "credential.update",
  CREDENTIAL_DELETE: "credential.delete",

  SESSION_OPEN: "session.open",
  SESSION_LIST: "session.list",
  SESSION_GET: "session.get",
  SESSION_READ: "session.read",
  SESSION_SEND: "session.send",
  SESSION_RESIZE: "session.resize",
  SESSION_CLOSE: "session.close",

  EXEC_START: "exec.start",
  SFTP_PUT: "sftp.put",
  SFTP_GET: "sftp.get",

  OPERATION_GET: "operation.get",
  OPERATION_LIST: "operation.list",
  OPERATION_WAIT: "operation.wait",
  OPERATION_CANCEL: "operation.cancel",

  EVENT_REPLAY: "event.replay",

  SETTINGS_LIST: "settings.list",
  SETTINGS_GET: "settings.get",
  SETTINGS_SET: "settings.set",

  AUDIT_LIST: "audit.list",
  AUDIT_EXPORT: "audit.export",

  NETWORK_STATUS: "network.status",
  NETWORK_CONNECT: "network.connect",
  NETWORK_DISCONNECT: "network.disconnect",
  NETWORK_NODE_LIST: "network.node.list",
  NETWORK_VIP_LIST: "network.vip.list",
  NETWORK_TOKEN_CREATE: "network.token.create",
  NETWORK_SET_DIRECT_MODE: "network.set_direct_mode",

  NODE_ENROLL: "node.enroll",
  NODE_DEPLOY: "node.deploy",
  NODE_INSTALL_COMMAND: "node.install_command",
  NODE_REVOKE: "node.revoke",

  SERVICE_LIST: "service.list",
  SERVICE_GET: "service.get",
  SERVICE_CREATE: "service.create",
  SERVICE_UPDATE: "service.update",
  SERVICE_DELETE: "service.delete",

  FORWARD_LIST: "forward.list",
  FORWARD_GET: "forward.get",
  FORWARD_CREATE: "forward.create",
  FORWARD_UPDATE: "forward.update",
  FORWARD_DELETE: "forward.delete",
  FORWARD_START: "forward.start",
  FORWARD_STOP: "forward.stop",
  FORWARD_STATUS: "forward.status",
} as const;
