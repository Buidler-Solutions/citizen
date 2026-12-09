import { ValidationPipe } from '@nestjs/common';
import { NestFactory } from '@nestjs/core';
import { NestExpressApplication } from '@nestjs/platform-express';
import { json, urlencoded } from 'express';
import { existsSync, mkdirSync } from 'fs';
import { join } from 'path';
import { AppModule } from './app.module';

const parseCorsOrigins = (): string[] => (process.env.CORS_ORIGIN?.split(',') ?? ['http://localhost:3000'])
  .map((origin) => origin.trim())
  .filter(Boolean);

// The onboarding site is often opened from a phone over the LAN, where the
// origin is a private address instead of localhost. Allow those so the form and
// wallet login work from the phone; public origins stay explicit.
const isLocalDevOrigin = (origin: string): boolean => {
  try {
    const { protocol, hostname } = new URL(origin);
    if (protocol !== 'http:' && protocol !== 'https:') return false;
    const host = hostname.replace(/^\[|\]$/g, '');
    if (host === 'localhost' || host === '127.0.0.1' || host === '::1') return true;
    const parts = host.split('.').map(Number);
    if (parts.length !== 4 || parts.some((value) => !Number.isInteger(value))) return false;
    const [a, b] = parts;
    return a === 10 || a === 127 || (a === 192 && b === 168) || (a === 172 && b >= 16 && b <= 31);
  } catch {
    return false;
  }
};

async function bootstrap() {
  const app = await NestFactory.create<NestExpressApplication>(AppModule);
  const maxRequestBodySize = process.env.MAX_REQUEST_BODY_SIZE ?? '150mb';

  app.use(json({ limit: maxRequestBodySize }));
  app.use(urlencoded({ extended: true, limit: maxRequestBodySize }));

  const uploadsRoot = join(process.cwd(), 'uploads');
  const castsRoot = join(uploadsRoot, 'casts');
  const siteBrandingRoot = join(uploadsRoot, 'site-branding');

  if (!existsSync(castsRoot)) {
    mkdirSync(castsRoot, { recursive: true });
  }

  if (!existsSync(siteBrandingRoot)) {
    mkdirSync(siteBrandingRoot, { recursive: true });
  }

  const allowedOrigins = parseCorsOrigins();

  app.useStaticAssets(uploadsRoot, {
    prefix: '/uploads/',
    setHeaders: (response) => {
      response.setHeader('Access-Control-Allow-Origin', '*');
    },
  });

  app.enableCors({
    origin: (origin, callback) => {
      if (!origin || allowedOrigins.includes(origin) || isLocalDevOrigin(origin)) {
        callback(null, true);
        return;
      }
      callback(null, false);
    },
    credentials: true,
  });

  app.useGlobalPipes(
    new ValidationPipe({
      whitelist: true,
      transform: true,
      forbidNonWhitelisted: true,
    }),
  );

  await app.listen(process.env.PORT ?? 3001);
}

void bootstrap();
