import type { Member } from './api';

export type Person = Pick<Member, 'principal_id' | 'email'>;

const holders = (people: readonly Person[], email: string) => new Set(people
  .filter((person) => person.email?.toLowerCase() === email.toLowerCase())
  .map((person) => person.principal_id));

export function personName(people: readonly Person[], id: string): string {
  const email = people.find((person) => person.principal_id === id)?.email;
  if (!email) { return id; }
  return holders(people, email).size > 1 ? `${email} (${id})` : email;
}

export function personId(people: readonly Person[], typed: string): string | null {
  const text = typed.trim();
  const named = people.find((person) => person.principal_id === text || personName(people, person.principal_id) === text);
  if (named) { return named.principal_id; }
  const [only, ...others] = holders(people, text);
  if (only !== undefined && others.length === 0) { return only; }
  return /^[^@\s#]+@[^@\s#]+$/.test(text) ? null : text;
}
