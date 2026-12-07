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
}

export interface Status {
  counts: [string, number][];
  verified: number;
  pausedReason: string | null;
}

export interface VerifiedFile {
  id: string;
  path: string;
  bytes: number;
  verifiedAt: number | null;
}

export const api = {
  connect: (endpoint: string) => invoke<Connection>('connect', { endpoint }),
  browse: (href: string | null) => invoke<Listing>('browse', { href }),
  preview: (href: string | null, requestId: number) =>
    invoke<ArrayBuffer | number[]>('preview_file', { href, requestId }),
  status: () => invoke<Status>('backup_status'),
  verified: (offset: number) => invoke<VerifiedFile[]>('verified_files', { offset }),
  chooseFiles: () => invoke<number>('choose_backup_files'),
  run: (resume: boolean) => invoke<boolean>('run_backup', { resume }),
  pause: () => invoke<void>('pause_backup'),
  restore: (id: string) => invoke<string | null>('restore_file', { id }),
};
