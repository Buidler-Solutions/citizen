const path = require('path');

/** @type {import('next').NextConfig} */
const nextConfig = {
  reactStrictMode: true,
  // Opened from a phone on the LAN, which Next 16 otherwise blocks for dev
  // resources, leaving the page rendered but not interactive.
  allowedDevOrigins: ['192.168.254.101', 'localhost', '127.0.0.1'],
  turbopack: {
    root: path.resolve(__dirname),
  },
};

module.exports = nextConfig;
