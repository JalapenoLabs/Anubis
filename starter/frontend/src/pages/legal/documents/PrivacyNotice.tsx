// Copyright © 2026 Jalapeno Labs

/**
 * The Privacy Notice, as published at the version `config/legal.yml` names.
 *
 * A placeholder. Replace it with your own notice, reviewed by a lawyer, before
 * the application serves anyone. It must describe what this application
 * really collects and who it really shares it with. See `TermsAndConditions`
 * for how the text is written and published.
 */
export function PrivacyNotice() {
  return <>
    <section aria-labelledby='scope'>
      <h2 id='scope'>What this notice covers</h2>
      <p>
        This Privacy Notice is a placeholder that ships with every new application. It does not describe how
        any real service handles personal information. Replace this page with your own notice before you
        publish.
      </p>
    </section>
    <section aria-labelledby='contact'>
      <h2 id='contact'>Contact</h2>
      <p>
        Privacy questions go to <a href='mailto:privacy@example.com'>privacy@example.com</a>.
      </p>
    </section>
  </>
}
