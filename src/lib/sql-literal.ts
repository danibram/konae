export function sqlText(value: string) {
  return `'${value.replaceAll("'", "''")}'`;
}
