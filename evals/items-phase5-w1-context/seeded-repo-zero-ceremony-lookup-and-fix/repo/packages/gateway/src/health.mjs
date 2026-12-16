// Module gateway/health
export const HEALTH_MODULE = "gateway:health";
export function describe_health() {
  return { package: "gateway", module: "health", host: "127.0.0.1" };
}
