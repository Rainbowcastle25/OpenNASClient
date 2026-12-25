import { invoke } from '@tauri-apps/api/core';

export interface Entry {
  href: string;
  path: string;
  name: string;
  directory: boolean;
  bytes: number | null;
  modifiedAt: number | null;
}

export interface Listing {
  entries: Entry[];
  skippedInvalid: number;
  duplicates: number;
  truncated: boolean;
}

export interface Connection {
  host: string;
  pinned: boolean;
  notice: string | null;
}

export interface PairingCompatibility {
  status: 'compatible' | 'update_client' | 'update_companion';
  companion_version: string;
  minimum_version: string | null;
}

export interface LinkSummary {
  name: string;
  host: string;
  fingerprint_prefix: string;
  compatibility: PairingCompatibility;
}

export interface PairedSummary {
  endpoint: string;
  name: string;
  compatibility: PairingCompatibility;
}

export interface Status {
  counts: [string, number][];
  verified: number;
  pausedReason: string | null;
  alerts: number;
}

export interface RunResult {
  stopped: boolean;
  notBackedUp: number;
}

export interface Added {
  queued: number;
  waiting: number;
  alreadyBackedUp: number;
  replacedOnNas: number;
  unchecked: number;
}

export interface VerifiedFile {
  id: string;
  path: string;
  bytes: number;
  verifiedAt: number | null;
}

export const api = {
  connect: (endpoint: string) => invoke<Connection>('connect', { endpoint }),
  reconnect: () => invoke<Connection | null>('reconnect'),
  inspectPairingLink: () => invoke<LinkSummary>('inspect_pairing_link'),
  pairWithLink: () => invoke<PairedSummary>('pair_with_link'),
  browse: (href: string | null) => invoke<Listing>('browse', { href }),
  preview: (href: string | null, requestId: number) =>
    invoke<ArrayBuffer | number[]>('preview_file', { href, requestId }),
  status: () => invoke<Status>('backup_status'),
  verified: (offset: number) => invoke<VerifiedFile[]>('verified_files', { offset }),
  chooseFiles: () => invoke<Added>('choose_backup_files'),
  run: (resume: boolean) => invoke<RunResult>('run_backup', { resume }),
  pause: () => invoke<void>('pause_backup'),
  save: (href: string) => invoke<string | null>('save_remote_file', { href }),
  open: (href: string) => invoke<void>('open_remote_file', { href }),
  cancelDownload: () => invoke<void>('cancel_download'),
  restore: (id: string) => invoke<string | null>('restore_file', { id }),
};
