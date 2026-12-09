import { hostRuntime, initializationFailed, restrictAbortSignalTimeout } from './starling-runtime.js';
import * as web from './web.js';
import * as app from 'konae:app-source';

if (initializationFailed()) {
  throw new Error('KONAE_INIT_EFFECT');
}

restrictAbortSignalTimeout(web.AbortSignal);
Object.assign(globalThis, {
  AbortController: web.AbortController,
  AbortSignal: web.AbortSignal,
  Blob: web.Blob,
  DOMException: web.DOMException,
  File: web.File,
  FormData: web.FormData,
  Headers: web.Headers,
  ReadableStream: web.ReadableStream,
  Request: web.Request,
  Response: web.Response,
});

export const { handle, spin } = hostRuntime(app, web.bufferedResponse, web.requestFromHost);
