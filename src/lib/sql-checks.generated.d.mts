export const memory: { readonly buffer: ArrayBuffer };
export function allocate(length: number): number;
export function check(input: number, length: number): number;
export function check_agent_limit(input: number, length: number): number;
export function scan(input: number, length: number, mode: number): number;
export function check_text(input: number, length: number, mode: number): number;
export function release_text(pointer: number, length: number): void;
export function release(input: number, length: number): void;
export function release_tokens(pointer: number, count: number): void;
