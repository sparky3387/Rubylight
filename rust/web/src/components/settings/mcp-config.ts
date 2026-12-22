/**
 * Pure MCP client configuration builder for Rubylight MCP Computer Use.
 * Never includes `--dev` flags, credentials, tokens, or host IP addresses.
 */
export interface McpClientConfig {
  readonly mcpServers: {
    readonly rubylight: {
      readonly command: 'rubylight-mcp';
      readonly args: readonly ['--target', 'auto'];
    };
  };
}

export const MCP_CLIENT_CONFIG: McpClientConfig = Object.freeze({
  mcpServers: Object.freeze({
    rubylight: Object.freeze({
      command: 'rubylight-mcp',
      args: Object.freeze(['--target', 'auto'] as const),
    }),
  }),
});

export const MCP_DOCTOR_COMMAND = 'rubylight-mcp --doctor';

/** JSON snippet suitable for Claude Desktop, Cursor, and Codex MCP configuration. */
export function mcpConfigSnippet(pretty = true): string {
  return pretty ? JSON.stringify(MCP_CLIENT_CONFIG, null, 2) : JSON.stringify(MCP_CLIENT_CONFIG);
}
