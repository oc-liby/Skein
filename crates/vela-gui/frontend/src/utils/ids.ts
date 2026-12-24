export function newIdempotencyKey(prefix: string): string {
  const random =
    typeof crypto !== "undefined" && "randomUUID" in crypto
      ? crypto.randomUUID()
      : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 12)}`;
  return `${prefix}:${random}`;
}

export function isValidHostId(value: string): boolean {
  return /^host_[0-9a-f]{32}$/.test(value);
}

export function isValidCredentialRef(value: string): boolean {
  return /^cred_[0-9a-f]{32}$/.test(value);
}

export function isValidNodeId(value: string): boolean {
  return /^node_[0-9a-f]{32}$/.test(value);
}
