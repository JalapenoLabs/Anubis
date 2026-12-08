// Copyright © 2026 Jalapeno Labs

/**
 * The Cookie Policy, as published at the version `config/legal.yml` names.
 *
 * A placeholder. Replace it with your own policy before the application
 * serves anyone, and list every cookie and storage key the site really sets.
 * A new version shows the cookie banner again. See `TermsAndConditions` for
 * how the text is written and published.
 */
export function CookiePolicy() {
  return <>
    <section aria-labelledby='cookies'>
      <h2 id='cookies'>The cookies we set</h2>
      <p>
        This Cookie Policy is a placeholder that ships with every new application. Replace this page with your
        own policy before you publish, listing each cookie by name, provider, purpose, category, and duration.
      </p>
      <table>
        <thead>
          <tr>
            <th scope='col'>Name</th>
            <th scope='col'>Purpose</th>
            <th scope='col'>Category</th>
            <th scope='col'>Duration</th>
          </tr>
        </thead>
        <tbody>
          <tr>
            <td>anubis_session</td>
            <td>Keeps you signed in.</td>
            <td>Strictly necessary</td>
            <td>30 days</td>
          </tr>
          <tr>
            <td>anubis.cookieConsent</td>
            <td>Remembers your cookie choice. Kept in your browser&apos;s local storage.</td>
            <td>Strictly necessary</td>
            <td>Until you clear it</td>
          </tr>
        </tbody>
      </table>
    </section>
  </>
}
