/**
 * Puts mail in the queue in the database, from which crates/rigo-api sends it.
 */

import { sql } from "../db/index.js";
import { passwordResetEmail, welcomeEmail } from "./email-templates.js";

type Templates = {
  "password-reset": { resetUrl: string; userName: string };
  welcome: { userName: string };
};

const LETTERS: { [T in keyof Templates]: (data: Templates[T]) => { subject: string; html: string } } = {
  "password-reset": (data) => ({
    subject: "Reset your Doable password",
    html: passwordResetEmail(data.resetUrl, data.userName),
  }),
  welcome: (data) => ({ subject: "Welcome to Doable!", html: welcomeEmail(data.userName) }),
};

export async function sendTemplatedEmail<T extends keyof Templates>(
  to: string,
  template: T,
  data: Templates[T],
): Promise<boolean> {
  const { subject, html } = LETTERS[template](data);
  try {
    await sql`
      INSERT INTO email_queue (to_address, subject, html, template, template_data)
      VALUES (${to}, ${subject}, ${html}, ${template}, ${sql.json(data as never)})
    `;
    return true;
  } catch (err) {
    console.error("[Email] Failed to enqueue templated email:", err);
    return false;
  }
}
