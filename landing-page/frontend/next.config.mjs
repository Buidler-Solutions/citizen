import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const workspaceRoot = path.resolve(__dirname, '..');

/** @type {import('next').NextConfig} */
const nextConfig = {
  reactStrictMode: true,
  // The onboarding site is opened from a phone on the LAN during testing.
  // Next 16 blocks client dev resources for unknown origins, which leaves the
  // page rendered but not interactive, so the LAN hosts have to be allowed.
  allowedDevOrigins: ['192.168.254.101', 'localhost', '127.0.0.1'],
  outputFileTracingRoot: workspaceRoot,
  turbopack: {
    root: workspaceRoot,
  },
};

export default nextConfig;
