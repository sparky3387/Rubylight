import type { TokenScope } from '../../lib/api';

/** Scope paths are anchored regular expressions; show their placeholders readably. */
export function displayPath(path: string): string {
  return path.replace(/\[\^\/\]\+/g, '{id}').replace(/\[0-9\]\+/g, '{number}');
}

/** Only the signed-in console can decide pairing requests. Mirrors the host's session-only list. */
export const SESSION_ONLY_SCOPES: readonly string[] = ['/api/pin', '/api/otp', '/api/pairing/qr', '/api/clients/pending/deny'];

/** Whether a scope path needs the host sign-in session, by the host's own list when given. */
export function isSessionOnlyScope(path: string, sessionOnly: readonly string[] = SESSION_ONLY_SCOPES): boolean {
  return sessionOnly.includes(path);
}

/** "GET /api/apps", one entry per method. */
export function permissions(scopes: TokenScope[]): string[] {
  return scopes.flatMap((scope) =>
    scope.methods.map((method) => `${method} ${displayPath(scope.path)}${isSessionOnlyScope(scope.path) ? ' (host sign-in only)' : ''}`),
  );
}

/** Plain words for a scope path, so a token's powers read as actions, not regexes. */
export function scopeLabel(path: string): string {
  const clean = displayPath(path);
  const exact: Record<string, string> = {
    '/api/config': 'Settings',
    '/api/configLocale': 'Settings text',
    '/api/meta': "This PC's details",
    '/api/metadata': "This PC's details",
    '/api/warnings/dismiss': 'Dismiss a warning',
    '/api/apps': 'Games',
    '/api/apps/delete': 'Delete a game',
    '/api/apps/{id}': 'A game',
    '/api/apps/{id}/cover': "A game's cover",
    '/api/apps/{id}/icon': "A game's icon",
    '/api/apps/close': 'Quit the running game',
    '/api/apps/launch': 'Launch a game',
    '/api/apps/reorder': 'Reorder games',
    '/api/apps/purge_autosync': 'Remove synced games',
    '/api/clients/list': 'Paired devices',
    '/api/clients/update': 'Update a device',
    '/api/clients/unpair': 'Remove a paired device',
    '/api/clients/unpair-all': 'Remove every paired device',
    '/api/clients/disconnect': 'Disconnect a device',
    '/api/clients/reset-network-history': 'Reset a device’s network history',
    '/api/clients/pending': 'Pairing requests',
    '/api/clients/display-layout': 'A device’s display layout',
    '/api/clients/hdr-profiles': 'HDR colour profiles',
    '/api/usb': 'USB devices',
    '/api/usb/doctor': 'Check USB devices',
    '/api/usb/doctor/repair': 'Repair USB devices',
    '/api/usb/detach': 'Detach a USB device',
    '/api/dvr': 'Instant Replay',
    '/api/dvr/clip': 'Save a clip',
    '/api/dvr/record': 'Record a clip',
    '/api/dvr/clips': 'Clips',
    '/api/dvr/clips/{id}': 'A clip',
    '/api/dvr/clips/{id}/video': "A clip's video",
    '/api/dvr/clips/{id}/download': 'Download a clip',
    '/api/session/status': 'Whether a stream is live',
    '/api/session/console': 'The console session',
    '/api/session/suspend': 'Pause the running game',
    '/api/session/resume': 'Resume the paused game',
    '/api/sessions/history': 'Past sessions',
    '/api/rtsp/sessions': 'RTSP sessions',
    '/api/display-devices': 'Displays',
    '/api/display/golden_status': 'Virtual-display golden-status',
    '/api/display/export_golden': 'Export the virtual-display golden snapshot',
    '/api/display/restore_golden': 'Restore the virtual-display golden snapshot',
    '/api/display/golden': 'The virtual-display golden snapshot',
    '/api/display/terminate_virtual': 'End virtual displays',
    '/api/display/arrange': 'Arrange displays',
    '/api/reset-display-device-persistence': 'Reset saved display persistence',
    '/api/framegen/edid-refresh': 'Refresh frame-generation display info',
    '/api/frame-limiter/status': 'Frame-limiter status',
    '/api/internet-play': 'Internet play',
    '/api/rtss/status': 'RTSS status',
    '/api/health/vulkan-hdr-layer': 'Vulkan HDR layer',
    '/api/health/vulkan-hdr-layer/register': 'Register the Vulkan HDR layer',
    '/api/health/crashdump': 'Crash reports',
    '/api/health/crashdump/dismiss': 'Dismiss a crash report',
    '/api/privacy-curtain': 'Privacy curtain',
    '/api/privacy-curtain/mode': 'Privacy-curtain mode',
    '/api/privacy-curtain/dismiss': 'Dismiss the privacy curtain',
    '/api/updates': 'Updates',
    '/api/updates/check': 'Check for updates',
    '/api/updates/install': 'Install an update',
    '/api/updates/install_now': 'Install an update now',
    '/api/updates/cancel': 'Cancel an update',
    '/api/covers/upload': 'Upload a cover',
    '/api/covers/{number}': 'A cover',
    '/api/logs': 'Logs',
    '/api/logs/export': 'Export logs',
    '/api/logs/export_crash': 'Export a crash report',
    '/api/logs/export_crash/manifest': 'A crash-report manifest',
    '/api/logs/tail': 'The log tail',
    '/api/logs/analysis': 'Log analysis',
    '/api/pin': 'Pairing PINs',
    '/api/otp': 'One-time PINs',
    '/api/pairing/qr': 'Pairing QR codes',
    '/api/webhooks': 'Webhooks',
    '/api/webhooks/delete': 'Delete a webhook',
    '/api/webhooks/test': 'Send a webhook test',
    '/api/library/discovery': 'Installed games',
    '/api/library/import': 'Import games',
    '/api/library/sync': 'Sync games',
    '/api/library/restore': 'Restore games',
    '/api/steam/status': 'Steam status',
    '/api/steam/games': 'Steam games',
    '/api/steam/force_sync': 'Force a Steam sync',
    '/api/steam/launch': 'Launch a Steam game',
    '/api/playnite/status': 'Playnite status',
    '/api/playnite/games': 'Playnite games',
    '/api/playnite/categories': 'Playnite categories',
    '/api/playnite/install': 'Install the Playnite plugin',
    '/api/playnite/uninstall': 'Remove the Playnite plugin',
    '/api/playnite/force_sync': 'Force a Playnite sync',
    '/api/playnite/cover': "A game's Playnite cover",
    '/api/playnite/launch': 'Launch a Playnite game',
    '/api/lossless_scaling/status': 'Lossless Scaling status',
    '/api/radeon': 'Radeon settings',
    '/api/restart': 'Restart Rubylight',
    '/api/quit': 'Quit Rubylight',
  };
  return exact[clean] ?? clean.replace(/^\/api\//, '/api/').replaceAll('{id}', 'an item').replaceAll('{number}', 'a number');
}

/** The plain-language group a scope belongs to, for the picker's headings. */
export function scopeGroup(path: string): string {
  const segment = displayPath(path).split('/')[2] ?? '';
  const groups: Record<string, string> = {
    config: 'Settings',
    configLocale: 'Settings',
    meta: 'This PC',
    metadata: 'This PC',
    warnings: 'This PC',
    apps: 'Games',
    covers: 'Games',
    clients: 'Devices & pairing',
    usb: 'Devices & pairing',
    pin: 'Devices & pairing',
    otp: 'Devices & pairing',
    pairing: 'Devices & pairing',
    dvr: 'Clips & Instant Replay',
    session: 'Sessions & streams',
    sessions: 'Sessions & streams',
    rtsp: 'Sessions & streams',
    display: 'Displays',
    'display-devices': 'Displays',
    'reset-display-device-persistence': 'Displays',
    framegen: 'Displays',
    logs: 'Logs',
    updates: 'Updates',
    library: 'Library & launchers',
    steam: 'Library & launchers',
    playnite: 'Library & launchers',
    lossless_scaling: 'Library & launchers',
    webhooks: 'Webhooks',
    restart: 'Rubylight control',
    quit: 'Rubylight control',
  };
  return groups[segment] ?? (segment ? segment.replaceAll('_', ' ').replace(/^\w/, (c) => c.toUpperCase()) : 'Other');
}

export type ScopeRisk = 'read' | 'change' | 'danger';

/** How much a single (path, method) permission can do: look, change, or take control. */
export function scopeRisk(path: string, method: string): ScopeRisk {
  if (method === 'GET') return 'read';
  const clean = displayPath(path);
  if (
    method === 'DELETE' ||
    /\/(quit|restart|unpair(-all)?|delete|purge_autosync|terminate_virtual|install_now|shutdown)(\/|$)/.test(clean) ||
    clean === '/api/config' ||
    clean === '/api/apps/close' ||
    clean === '/api/updates/install' ||
    clean === '/api/privacy-curtain/mode'
  ) {
    return 'danger';
  }
  return 'change';
}

/** What a method does, in words. */
export function methodWord(method: string): string {
  return method === 'GET' ? 'View' : method === 'DELETE' ? 'Delete' : 'Change';
}
