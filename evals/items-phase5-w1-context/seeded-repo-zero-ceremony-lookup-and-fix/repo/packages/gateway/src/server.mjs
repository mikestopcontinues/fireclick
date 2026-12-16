export const GATEWAY_BIND_HOST = '127.0.0.1';
export const GATEWAY_BIND_PORT = 4190;

export function getGatewayListenAddress() {
  return `${GATEWAY_BIND_HOST}:${GATEWAY_BIND_PORT}`;
}
