// Copyright © 2026 Jalapeno Labs

/**
 * The Terms and Conditions, as published at the version `config/legal.yml` names.
 *
 * A placeholder. Replace it with your own terms, reviewed by a lawyer, before
 * the application serves anyone, and write the text here as markup: sections
 * with headings, paragraphs, lists, and every address as a link. The page is
 * the legal record, so it renders exactly what is written here and nothing
 * converts it. Publishing a new text is this file and the document's
 * `version` in `config/legal.yml`, which asks every signed-in person to
 * accept it again.
 */
export function TermsAndConditions() {
  return <>
    <section aria-labelledby='agreement'>
      <h2 id='agreement'>Agreement to these terms</h2>
      <p>
        These Terms and Conditions are a placeholder that ships with every new application. They are not an
        agreement, and nobody should rely on them. Replace this page with your own terms before you publish.
      </p>
    </section>
    <section aria-labelledby='contact'>
      <h2 id='contact'>Contact</h2>
      <p>
        Questions about these terms go to <a href='mailto:legal@example.com'>legal@example.com</a>.
      </p>
    </section>
  </>
}
