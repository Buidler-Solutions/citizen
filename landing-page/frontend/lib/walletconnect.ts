'use client';

import SignClient from '@walletconnect/sign-client';

const CITIZEN_NAMESPACE = 'citizen';
const CITIZEN_CHAIN = 'citizen:mainnet';

const CITIZEN_METHODS = [
  'ctzn_signAuthChallenge',
  'ctzn_signCitizenTx',
  'ctzn_decryptTransaction',
  'ctzn_getKeyMaterial',
  'ctzn_getEncryptionPublicKey',
  'ctzn_getCitizenSigner',
];

export const walletConnectProjectId =
  process.env.NEXT_PUBLIC_WALLETCONNECT_PROJECT_ID ?? 'citizen-wallet-mobile';

export function isWalletConnectConfigured(): boolean {
  return Boolean(process.env.NEXT_PUBLIC_WALLETCONNECT_PROJECT_ID);
}

let clientPromise: Promise<SignClient> | null = null;

export async function getWalletConnectClient(): Promise<SignClient> {
  clientPromise ??= SignClient.init({
    projectId: walletConnectProjectId,
    metadata: {
      name: 'Citizen Onboarding',
      description: 'Citizen onboarding site',
      url: typeof window !== 'undefined' ? window.location.origin : 'http://localhost:3200',
      icons: ['https://Buidler-Solutions.github.io/citizen/icons/icon-192.png'],
    },
  });
  return clientPromise;
}

export type MobileWalletConnection = {
  uri: string;
  approved: Promise<string>;
};

export async function connectMobileWallet(): Promise<MobileWalletConnection> {
  const client = await getWalletConnectClient();
  const { uri, approval } = await client.connect({
    requiredNamespaces: {
      [CITIZEN_NAMESPACE]: {
        chains: [CITIZEN_CHAIN],
        methods: CITIZEN_METHODS,
        events: [],
      },
    },
  });
  if (!uri) {
    throw new Error('WalletConnect did not return a pairing URI.');
  }
  return {
    uri,
    approved: approval().then((session) => session.topic),
  };
}

export async function walletConnectRequest(
  topic: string,
  method: string,
  params: unknown[],
): Promise<unknown> {
  const client = await getWalletConnectClient();
  return client.request({
    topic,
    chainId: CITIZEN_CHAIN,
    request: { method, params },
  });
}

export async function disconnectMobileWallet(topic: string): Promise<void> {
  const client = await getWalletConnectClient();
  await client.disconnect({
    topic,
    reason: { code: 6000, message: 'Onboarding session finished' },
  });
}
