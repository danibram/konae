export const memory: { readonly buffer: ArrayBuffer };
export function allocate(length: number): number;
export function check(input: number, length: number): number;
export function scan(input: number, length: number): number;
export function release(input: number, length: number): void;
export function release_tokens(pointer: number, count: number): void;
