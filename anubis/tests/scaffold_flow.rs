//! `anubis scaffold` against a real copy of the starter application.
//!
//! The scaffolder's inputs are files the application owns, so the only honest
//! test is to run the real binary in a real application tree: the starter is
//! copied to a scratch directory, models and fields are scaffolded into it,
//! and the result is inspected as text. Compiling the copy is left to the
//! workspace's own `cargo test`, which builds the starter after a scaffold
//! during development, and to the frontend toolchain, which typechecks and
//! lints it.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ANUBIS: &str = env!("CARGO_BIN_EXE_anubis");

/// Directories that are build output rather than application source.
const SKIPPED: [&str; 5] = ["target", "node_modules", "dist", ".vite", "coverage"];

/// Names the living templates use that must never survive a transformation.
const TEMPLATE_TOKENS: [&str; 11] = [
    "CreativeConcept",
    "creativeConcept",
    "creative_concept",
    "CREATIVE_CONCEPT",
    "creative-concept",
    "TangibleThing",
    "tangibleThing",
    "tangible_thing",
    "TANGIBLE_THING",
    "absolutely_abstract",
    "completely_concrete",
];

/// The names the deepest template adds, which must not survive either.
const DEEP_TEMPLATE_TOKENS: [&str; 6] = [
    "GranularDetail",
    "granularDetail",
    "granular_detail",
    "GRANULAR_DETAIL",
    "granular-detail",
    "exceedingly_granular",
];

/// The names the join template adds, which must not survive either.
const JOIN_TEMPLATE_TOKENS: [&str; 8] = [
    "IncidentalLinkage",
    "incidentalLinkage",
    "incidental_linkage",
    "PeripheralNotion",
    "peripheralNotion",
    "peripheral_notion",
    "incidentally_linked",
    "merely_peripheral",
];

/// The names the webhook template adds, which must not survive either.
const WEBHOOK_TEMPLATE_TOKENS: [&str; 6] = [
    "HypotheticalSender",
    "hypotheticalSender",
    "hypothetical_sender",
    "hypothetical-sender",
    "HYPOTHETICAL_SENDER",
    "hypothetically_remote",
];

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scaffold run inspected artifact by artifact"
)]
fn scaffolding_two_models_writes_a_full_stack_slice() {
    let app = copy_starter("full-slice");

    let output = scaffold(&app, &["Project", "Team", "name:text_field"]);
    assert!(
        output.status.success(),
        "scaffolding Project failed: {}",
        stderr(&output),
    );

    let output = scaffold(&app, &["Goal", "Project,Team", "name:text_field"]);
    assert!(
        output.status.success(),
        "scaffolding Goal failed: {}",
        stderr(&output),
    );

    // Every artifact one run owes the application.
    for expected in [
        "backend/src/projects/mod.rs",
        "backend/src/projects/model.rs",
        "backend/src/projects/routes.rs",
        "backend/src/goals/mod.rs",
        "backend/src/goals/model.rs",
        "backend/src/goals/routes.rs",
        "backend/tests/projects_flow.rs",
        "backend/tests/goals_flow.rs",
        "frontend/src/api/routes/projectRoutes.ts",
        "frontend/src/components/ProjectForm.tsx",
        "frontend/src/pages/ProjectPage.tsx",
        "frontend/src/pages/ProjectsPage.tsx",
        "frontend/src/locales/models/projects.en-US.json",
        "frontend/src/api/routes/goalRoutes.ts",
        "frontend/src/components/GoalForm.tsx",
        "frontend/src/components/GoalsSection.tsx",
        "frontend/src/pages/GoalPage.tsx",
        "frontend/src/locales/models/goals.en-US.json",
    ] {
        assert!(app.join(expected).is_file(), "missing {expected}");
    }
    // A nested model owns a show page, which is what the depth below it
    // attaches to, and no list page: its table is the section above.
    assert!(app.join("frontend/src/pages/GoalPage.tsx").is_file());
    assert!(!app.join("frontend/src/pages/GoalsPage.tsx").exists());
    let project_migration = migration(&app, "_create_projects");
    assert!(project_migration.join("up.sql").is_file());
    assert!(project_migration.join("down.sql").is_file());
    let goal_migration = migration(&app, "_create_goals");
    assert!(goal_migration.join("up.sql").is_file());

    // The migration carries the table, its index, and the shared trigger.
    let up = read(&project_migration.join("up.sql"));
    assert!(up.contains("CREATE TABLE projects ("), "up.sql: {up}");
    assert!(up.contains("team_id UUID NOT NULL REFERENCES teams(id)"));
    assert!(up.contains("CREATE TRIGGER set_updated_at BEFORE UPDATE ON projects"));
    assert_eq!(
        read(&project_migration.join("down.sql")).trim(),
        "DROP TABLE projects;"
    );
    assert!(read(&goal_migration.join("up.sql")).contains("REFERENCES projects(id)"));

    // The nested model reaches its parent through the module the earlier
    // scaffold created, not through the template it came from.
    let goal_model = read(&app.join("backend/src/goals/model.rs"));
    assert!(
        goal_model.contains("use crate::projects::Project;"),
        "{goal_model}"
    );
    assert!(goal_model.contains("pub async fn valid_projects("));
    assert!(goal_model.contains("pub project_id: Uuid,"));

    // No template name survives anywhere in the generated files.
    for generated in [
        "backend/src/projects/model.rs",
        "backend/src/projects/routes.rs",
        "backend/src/goals/model.rs",
        "backend/src/goals/routes.rs",
        "backend/tests/projects_flow.rs",
        "backend/tests/goals_flow.rs",
        "frontend/src/api/routes/projectRoutes.ts",
        "frontend/src/api/routes/goalRoutes.ts",
        "frontend/src/components/ProjectForm.tsx",
        "frontend/src/components/GoalsSection.tsx",
        "frontend/src/pages/ProjectPage.tsx",
        "frontend/src/pages/ProjectsPage.tsx",
        "frontend/src/pages/GoalPage.tsx",
        "frontend/src/locales/models/projects.en-US.json",
        "frontend/src/locales/models/goals.en-US.json",
    ] {
        let contents = read(&app.join(generated));
        for token in TEMPLATE_TOKENS {
            assert!(
                !contents.contains(token),
                "{generated} still contains `{token}`",
            );
        }
    }

    // The shared files received their insertions, above the anchors, once.
    let schema = read(&app.join("backend/src/schema.rs"));
    assert!(schema.contains("    projects (id) {"), "{schema}");
    assert!(schema.contains("    goals (id) {"));
    assert!(schema.contains("diesel::joinable!(goals -> projects (project_id));"));
    assert!(schema.contains("diesel::allow_tables_to_appear_in_same_query!(projects, goals);"));
    assert!(
        !schema.contains("diesel::joinable!(projects ->"),
        "a team-owned model joins nothing: {schema}",
    );
    assert_anchored(&schema, "🐺 anubis:tables", "projects (id) {");
    assert_anchored(&schema, "🐺 anubis:joins", "diesel::joinable!(goals");

    let library = read(&app.join("backend/src/lib.rs"));
    assert!(library.contains("pub mod projects;"), "{library}");
    assert!(library.contains("pub mod goals;"));
    assert!(
        library.contains("router = router.merge(projects::router(pool.clone(), roles.clone()));")
    );
    assert_anchored(&library, "🐺 anubis:modules", "pub mod projects;");
    assert_anchored(&library, "🐺 anubis:routes", "merge(goals::router");

    // Both surfaces are mounted, and the model's paths join the application's
    // own OpenAPI document.
    assert!(
        library
            .contains("router = router.merge(projects::api_router(pool.clone(), roles.clone()));"),
        "{library}",
    );
    assert!(library.contains("document.merge(goals::openapi());"));
    assert_anchored(&library, "🐺 anubis:api-routes", "merge(goals::api_router");
    assert_anchored(
        &library,
        "🐺 anubis:api-docs",
        "document.merge(projects::openapi());",
    );

    // The generated `/api/v1` handlers are the model's own, under its own path.
    let project_routes = read(&app.join("backend/src/projects/routes.rs"));
    assert!(
        project_routes.contains("path = \"/api/v1/projects\","),
        "{project_routes}",
    );
    assert!(project_routes.contains("operation_id = \"listProjects\","));
    assert!(project_routes.contains("pub fn api_router(pool: DbPool, roles: RoleSet) -> Router {"));
    assert!(project_routes.contains("caller.require(&state.roles, Action::Read, MODEL)?;"));
    let goal_routes = read(&app.join("backend/src/goals/routes.rs"));
    assert!(
        goal_routes.contains("path = \"/api/v1/projects/{project_id}/goals\","),
        "{goal_routes}",
    );

    let roles = read(&app.join("config/roles.yml"));
    assert_eq!(roles.matches("Project: [read]").count(), 1, "{roles}");
    assert_eq!(roles.matches("Project: [manage]").count(), 1);
    assert_eq!(roles.matches("Goal: [read]").count(), 1);
    assert_anchored(&roles, "🐺 anubis:models:default", "Project: [read]");
    assert_anchored(&roles, "🐺 anubis:models:editor", "Goal: [manage]");

    // The frontend's permissions module is regenerated in the same run.
    let generated_roles = read(&app.join("frontend/src/roles.generated.ts"));
    assert!(generated_roles.contains("Project"), "{generated_roles}");
    assert!(generated_roles.contains("Goal"));

    // A team-owned model owns its urls, its routes, and a navigation entry;
    // a nested one owns the url and route of its show page alone.
    let urls = read(&app.join("frontend/src/urls.ts"));
    assert!(urls.contains("projects: '/projects',"), "{urls}");
    assert!(urls.contains("project: '/projects/:projectId',"));
    assert!(urls.contains("goal: '/goals/:goalId',"));
    assert!(!urls.contains("goals: '/goals',"), "{urls}");
    assert!(urls.contains("export function getProjectUrl(projectId: string): string {"));
    assert!(urls.contains("export function getGoalUrl(goalId: string): string {"));
    assert_anchored(&urls, "🐺 anubis:urls", "projects: '/projects',");
    assert_anchored(&urls, "🐺 anubis:url-factories", "getProjectUrl");

    let application = read(&app.join("frontend/src/App.tsx"));
    assert!(
        application.contains("import { ProjectsPage } from './pages/ProjectsPage'"),
        "{application}",
    );
    assert!(application.contains("path={UrlTree.project}"));
    assert!(application.contains("<GoalPage />"));
    assert!(!application.contains("<GoalsPage />"));
    assert_anchored(&application, "🐺 anubis:page-imports", "ProjectsPage }");
    assert_anchored(&application, "🐺 anubis:routes", "<ProjectsPage />");

    // Only the chain's root reaches the navigation: a nested model is opened
    // from the record that owns it. The entry lands in the one list the shell
    // renders from twice, so it shows up inline and in the collapsed menu.
    let shell = read(&app.join("frontend/src/components/AppShell.tsx"));
    assert!(
        shell.contains("{ to: UrlTree.projects, label: t('projects.navLink') },"),
        "{shell}",
    );
    assert!(!shell.contains("t('goals.navLink')"), "{shell}");
    assert_anchored(&shell, "🐺 anubis:nav", "UrlTree.projects");
    assert!(shell.contains("navLinks.map"), "{shell}");

    let i18n = read(&app.join("frontend/src/i18n.ts"));
    assert!(i18n.contains("import goalsEnUS from './locales/models/goals.en-US.json'"));
    assert!(i18n.contains("...projectsEnUS,"), "{i18n}");
    assert_anchored(&i18n, "🐺 anubis:locale-imports", "projectsEnUS from");
    assert_anchored(&i18n, "🐺 anubis:locales", "...goalsEnUS,");

    // The generated form renders the field components, one per attribute.
    let form = read(&app.join("frontend/src/components/ProjectForm.tsx"));
    assert!(form.contains("} from '@jalapenolabs/anubis'"), "{form}");
    assert!(form.contains("  TextAreaField,\n  TextField,\n"));
    assert!(form.contains("label={t('projects.fields.name')}"));
    assert!(form.contains("help={t('projects.fields.descriptionHelp')}"));

    // The nested model attaches to the page the parent's own scaffold wrote,
    // and the template's own child is not carried along with it.
    let page = read(&app.join("frontend/src/pages/ProjectPage.tsx"));
    assert!(
        page.contains("<GoalsSection projectId={projectId} teamId={teamId} />"),
        "{page}"
    );
    assert!(!page.contains("🐺 anubis:template-only"), "{page}");
    assert_anchored(&page, "🐺 anubis:children", "<GoalsSection");
    assert_anchored(&page, "🐺 anubis:child-imports", "import { GoalsSection }");

    // A second run refuses cleanly, leaving the first run's work alone.
    let rerun = scaffold(&app, &["Project", "Team", "name:text_field"]);
    assert!(!rerun.status.success(), "a repeat scaffold must refuse");
    assert!(
        stderr(&rerun).contains("backend/src/projects already exists"),
        "unexpected error: {}",
        stderr(&rerun),
    );
    assert_eq!(
        read(&app.join("config/roles.yml"))
            .matches("Project: [read]")
            .count(),
        1,
        "a refused run must not touch the shared files",
    );

    std::fs::remove_dir_all(&app).expect("scratch directories are removable");
}

/// Three levels of ownership: the chain, the pages, and the team's whereabouts.
///
/// Depth three is where the ownership rules stop being a rename and start
/// being a design, so this reads the generated code for the three things the
/// design turns on: the chain query joins twice, the team is read off the
/// chain's root rather than off a column, and the grandchild attaches to a
/// page its nested parent's own scaffold wrote.
#[test]
fn a_grandchild_scaffolds_through_two_parents() {
    let app = copy_starter("three-levels");

    for (model, ownership) in [
        ("Project", "Team"),
        ("Goal", "Project,Team"),
        ("Task", "Goal,Project,Team"),
    ] {
        let output = scaffold(&app, &[model, ownership, "name:text_field"]);
        assert!(
            output.status.success(),
            "scaffolding {model} failed: {}",
            stderr(&output),
        );
    }

    for expected in [
        "backend/src/tasks/model.rs",
        "backend/src/tasks/routes.rs",
        "backend/tests/tasks_flow.rs",
        "frontend/src/api/routes/taskRoutes.ts",
        "frontend/src/components/TaskForm.tsx",
        "frontend/src/components/TasksSection.tsx",
        "frontend/src/pages/TaskPage.tsx",
        "frontend/src/locales/models/tasks.en-US.json",
    ] {
        assert!(app.join(expected).is_file(), "missing {expected}");
    }
    // A grandchild is listed on its parent's page, so it owns no list page.
    assert!(!app.join("frontend/src/pages/TasksPage.tsx").exists());

    // The table hangs off its immediate parent and carries no tenant column:
    // the team is a join away, and a copy of it is what could drift.
    let up = read(&migration(&app, "_create_tasks").join("up.sql"));
    assert!(
        up.contains("goal_id UUID NOT NULL REFERENCES goals(id) ON DELETE CASCADE"),
        "{up}",
    );
    assert!(!up.contains("team_id"), "a grandchild stores no team: {up}");

    // Diesel needs every pair of tables the chain query joins declared.
    let schema = read(&app.join("backend/src/schema.rs"));
    assert!(
        schema.contains("diesel::joinable!(tasks -> goals (goal_id));"),
        "{schema}",
    );
    assert!(schema.contains("diesel::allow_tables_to_appear_in_same_query!(goals, tasks);"));
    assert!(schema.contains("diesel::allow_tables_to_appear_in_same_query!(projects, tasks);"));

    // The model walks the whole chain in one query, and reaches its team
    // through the root rather than through a column of its own.
    let model = read(&app.join("backend/src/tasks/model.rs"));
    assert!(model.contains("use crate::goals::Goal;"), "{model}");
    assert!(model.contains("use crate::projects::Project;"));
    assert!(model.contains(".inner_join(goals::table.inner_join(projects::table))"));
    assert!(model.contains("projects::team_id.eq(team_id)"));
    assert!(model.contains("pub async fn valid_goals("));
    assert!(model.contains("pub goal_id: Uuid,"));
    assert!(!model.contains("pub team_id: Uuid,"));

    // Both surfaces authorize through the parent's own loader, so a crafted
    // path is refused at the first hop as well as the last.
    let routes = read(&app.join("backend/src/tasks/routes.rs"));
    assert!(
        routes.contains("path = \"/api/v1/goals/{goal_id}/tasks\","),
        "{routes}",
    );
    assert!(routes.contains("Goal::load_for_member(connection, roles, user_id, goal_id)"));
    assert!(routes.contains("Goal::load_for_team(connection, caller.team.id, goal_id)"));
    assert!(routes.contains("let team_id = project.team_id;"));

    // No template name survives, at any of the three depths.
    for generated in [
        "backend/src/tasks/model.rs",
        "backend/src/tasks/routes.rs",
        "backend/tests/tasks_flow.rs",
        "frontend/src/api/routes/taskRoutes.ts",
        "frontend/src/components/TasksSection.tsx",
        "frontend/src/pages/TaskPage.tsx",
        "frontend/src/locales/models/tasks.en-US.json",
    ] {
        let contents = read(&app.join(generated));
        for token in TEMPLATE_TOKENS.into_iter().chain(DEEP_TEMPLATE_TOKENS) {
            assert!(
                !contents.contains(token),
                "{generated} still contains `{token}`",
            );
        }
    }

    // The grandchild attaches to the page its nested parent's scaffold wrote,
    // which is the whole reason a nested model gained one.
    let page = read(&app.join("frontend/src/pages/GoalPage.tsx"));
    assert!(
        page.contains("<TasksSection goalId={goalId} teamId={teamId} />"),
        "{page}",
    );
    assert_anchored(&page, "🐺 anubis:children", "<TasksSection");
    assert_anchored(&page, "🐺 anubis:child-imports", "import { TasksSection }");

    // And a field added afterwards reaches the grandchild's own artifacts.
    let output = scaffold_field(&app, &["Task", "effort:number_field"]);
    assert!(
        output.status.success(),
        "scaffolding a field at depth three failed: {}",
        stderr(&output),
    );
    assert!(read(&app.join("backend/src/tasks/model.rs")).contains("pub effort: Option<i32>,"));
    assert!(read(&app.join("frontend/src/components/TasksSection.tsx")).contains("task.effort"));
    assert!(read(&app.join("frontend/src/pages/TaskPage.tsx")).contains("record?.effort"));
    assert!(
        read(&app.join("frontend/src/locales/models/tasks.en-US.json")).contains("\"effort\":"),
    );

    std::fs::remove_dir_all(&app).expect("scratch directories are removable");
}

/// The same command serves an application stamped by `anubis new`, which is
/// the only application most developers ever scaffold into.
#[test]
fn a_stamped_application_scaffolds_the_same_way() {
    let scratch = std::env::temp_dir().join(format!("anubis-scaffold-new-{}", std::process::id()));
    if scratch.exists() {
        std::fs::remove_dir_all(&scratch).expect("scratch directories are removable");
    }
    std::fs::create_dir_all(&scratch).expect("scratch directories are creatable");

    let stamped = Command::new(ANUBIS)
        .args(["new", "acme-crm"])
        .current_dir(&scratch)
        .output()
        .expect("the anubis binary runs");
    assert!(
        stamped.status.success(),
        "anubis new failed: {}",
        stderr(&stamped)
    );

    let app = scratch.join("acme-crm");
    // From a subdirectory, so the app-root search has to walk up.
    let output = Command::new(ANUBIS)
        .args(["scaffold", "model", "Invoice", "Team", "name:text_field"])
        .current_dir(app.join("backend/src"))
        .output()
        .expect("the anubis binary runs");
    assert!(
        output.status.success(),
        "scaffolding into a stamped app failed: {}",
        stderr(&output),
    );

    assert!(app.join("backend/src/invoices/model.rs").is_file());
    let test = read(&app.join("backend/tests/invoices_flow.rs"));
    assert!(
        test.contains("the_invoice_slice_serves_full_crud"),
        "the stamped test keeps its narrative: {test}",
    );
    let support = read(&app.join("backend/tests/support/mod.rs"));
    assert!(
        support.contains("acme_crm::APP_MIGRATIONS"),
        "the stamped app keeps its own crate name: {support}",
    );

    // Every template travels with the stamped app, the webhook one included,
    // and its narrative is stamped against the app's own crate name.
    let output = scaffold_webhook(&app, &["Stripe"]);
    assert!(
        output.status.success(),
        "scaffolding a receiver into a stamped app failed: {}",
        stderr(&output),
    );
    let narrative = read(&app.join("backend/tests/stripe_webhooks_flow.rs"));
    assert!(
        narrative.contains("acme_crm::stripe_webhooks::"),
        "the stamped narrative reaches its own crate: {narrative}",
    );

    std::fs::remove_dir_all(&scratch).expect("scratch directories are removable");
}

/// The starter's own pages a full-stack scaffold reads: every model template's
/// frontend files and the join template's route module. Without them the
/// starter is an application that keeps a frontend of its own.
const TEMPLATE_PAGES: [&str; 16] = [
    "frontend/src/api/routes/creativeConceptRoutes.ts",
    "frontend/src/components/CreativeConceptForm.tsx",
    "frontend/src/locales/models/creativeConcepts.en-US.json",
    "frontend/src/pages/CreativeConceptPage.tsx",
    "frontend/src/pages/CreativeConceptsPage.tsx",
    "frontend/src/api/routes/tangibleThingRoutes.ts",
    "frontend/src/components/TangibleThingForm.tsx",
    "frontend/src/components/TangibleThingsSection.tsx",
    "frontend/src/locales/models/tangibleThings.en-US.json",
    "frontend/src/pages/TangibleThingPage.tsx",
    "frontend/src/api/routes/granularDetailRoutes.ts",
    "frontend/src/components/GranularDetailForm.tsx",
    "frontend/src/components/GranularDetailsSection.tsx",
    "frontend/src/locales/models/granularDetails.en-US.json",
    "frontend/src/pages/GranularDetailPage.tsx",
    "frontend/src/api/routes/incidentalLinkageRoutes.ts",
];

/// The files a full-stack scaffold wires a model's pages into.
const SHARED_FRONTEND: [&str; 4] = [
    "frontend/src/i18n.ts",
    "frontend/src/urls.ts",
    "frontend/src/App.tsx",
    "frontend/src/components/AppShell.tsx",
];

/// An application that keeps its own frontend scaffolds the backend alone: a
/// model, a nested model, a field, a join, and the association reading through
/// it, none of which reads or writes a page, and each of which names the
/// frontend files it left out.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one backend-only domain inspected command by command"
)]
fn a_backend_only_scaffold_needs_no_template_pages() {
    let app = copy_starter("backend-only");
    for page in TEMPLATE_PAGES {
        std::fs::remove_file(app.join(page)).expect("the template pages are removable");
    }
    let shared_before = SHARED_FRONTEND.map(|relative| read(&app.join(relative)));

    // Without the flag, the run stops at the first page it would stamp from,
    // writes nothing, and says what to pass instead.
    let refused = scaffold(&app, &["Invoice", "Team"]);
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("creativeConceptRoutes.ts is missing")
            && stderr(&refused).contains("--backend-only"),
        "a missing template page must point at the flag: {}",
        stderr(&refused),
    );
    assert!(!app.join("backend/src/invoices").exists());

    let model = scaffold(
        &app,
        &[
            "Invoice",
            "Team",
            "name:text_field",
            "amount:number_field",
            "--backend-only",
        ],
    );
    assert!(
        model.status.success(),
        "a backend-only model failed: {}",
        stderr(&model),
    );
    for relative in [
        "backend/src/invoices/mod.rs",
        "backend/src/invoices/model.rs",
        "backend/src/invoices/routes.rs",
        "backend/tests/invoices_flow.rs",
    ] {
        assert!(app.join(relative).is_file(), "{relative} must be written");
    }
    migration(&app, "_create_invoices");
    let invoice_model = read(&app.join("backend/src/invoices/model.rs"));
    assert!(
        invoice_model.contains("pub amount: Option<i32>,"),
        "the run's own fields reach the backend: {invoice_model}",
    );
    for token in TEMPLATE_TOKENS {
        assert!(
            !invoice_model.contains(token),
            "`{token}` survived the transform"
        );
    }
    assert!(read(&app.join("backend/src/lib.rs")).contains("invoices::router("));
    assert!(read(&app.join("config/roles.yml")).contains("Invoice:"));
    // The roles module is compiled from roles.yml, not stamped from a page, so
    // it stays in step whenever the application has one.
    assert!(read(&app.join("frontend/src/roles.generated.ts")).contains("Invoice"));

    let printed = stdout(&model);
    for left_out in [
        "left out (--backend-only)",
        "frontend/src/api/routes/invoiceRoutes.ts",
        "frontend/src/pages/InvoicesPage.tsx",
        "frontend/src/components/AppShell.tsx",
    ] {
        assert!(
            printed.contains(left_out),
            "`{left_out}` unreported:\n{printed}"
        );
    }
    for unwritten in [
        "frontend/src/api/routes/invoiceRoutes.ts",
        "frontend/src/components/InvoiceForm.tsx",
        "frontend/src/locales/models/invoices.en-US.json",
        "frontend/src/pages/InvoicePage.tsx",
        "frontend/src/pages/InvoicesPage.tsx",
    ] {
        assert!(
            !app.join(unwritten).exists(),
            "{unwritten} must not be written"
        );
    }

    // A nested model attaches to no page, so its parent never needed one.
    let nested = scaffold(
        &app,
        &[
            "InvoiceLine",
            "Invoice,Team",
            "name:text_field",
            "--backend-only",
        ],
    );
    assert!(
        nested.status.success(),
        "a backend-only nested model failed: {}",
        stderr(&nested),
    );
    assert!(app.join("backend/src/invoice_lines/model.rs").is_file());
    assert!(stdout(&nested).contains("frontend/src/pages/InvoicePage.tsx"));

    let field = scaffold_field(&app, &["Invoice", "paid:boolean", "--backend-only"]);
    assert!(
        field.status.success(),
        "a backend-only field failed: {}",
        stderr(&field),
    );
    assert!(read(&app.join("backend/src/invoices/model.rs")).contains("pub paid: bool,"));
    assert!(read(&app.join("backend/tests/invoices_flow.rs")).contains("\"paid\""));
    let printed = stdout(&field);
    assert!(
        printed.contains("frontend/src/components/InvoiceForm.tsx")
            && printed.contains("frontend/src/locales/models/invoices.en-US.json"),
        "the field's frontend half must be named as left out:\n{printed}",
    );
    assert!(
        !printed.contains("not found, so not updated"),
        "a page left out on purpose is not a missing one:\n{printed}",
    );

    let label = scaffold(
        &app,
        &["Label", "Team", "name:text_field", "--backend-only"],
    );
    assert!(label.status.success(), "{}", stderr(&label));
    let join = scaffold_join(
        &app,
        &[
            "InvoiceLabel",
            "invoice_id{class_name=Invoice}",
            "label_id{class_name=Label}",
            "--backend-only",
        ],
    );
    assert!(
        join.status.success(),
        "a backend-only join failed: {}",
        stderr(&join),
    );
    assert!(app.join("backend/src/invoice_labels/model.rs").is_file());
    assert!(
        !app.join("frontend/src/api/routes/invoiceLabelRoutes.ts")
            .exists()
    );
    let printed = stdout(&join);
    assert!(
        printed.contains("frontend/src/api/routes/invoiceLabelRoutes.ts")
            && printed.contains(
                "anubis scaffold field --backend-only Invoice label_ids:super_select{class_name=Label}"
            ),
        "the join names what it left out and the field to run next:\n{printed}",
    );

    let association = scaffold_field(
        &app,
        &[
            "Invoice",
            "label_ids:super_select{class_name=Label}",
            "--backend-only",
        ],
    );
    assert!(
        association.status.success(),
        "a backend-only association failed: {}",
        stderr(&association),
    );
    assert!(
        read(&app.join("backend/src/invoices/routes.rs")).contains("label_ids: Option<Vec<Uuid>>,")
    );

    // No run touched a page the application keeps for itself.
    for (relative, before) in SHARED_FRONTEND.iter().zip(&shared_before) {
        assert_eq!(
            &read(&app.join(relative)),
            before,
            "{relative} must be untouched"
        );
    }

    std::fs::remove_dir_all(&app).expect("scratch directories are removable");
}

/// An application that serves no frontend at all is still an application to a
/// backend-only scaffold, and the roles module it does not have is named
/// rather than written.
#[test]
fn an_application_without_a_frontend_scaffolds_its_backend() {
    let app = copy_starter("no-frontend");
    std::fs::remove_dir_all(app.join("frontend")).expect("the frontend is removable");

    // A full-stack run names the flag rather than saying it found no application.
    let refused = scaffold(&app, &["Invoice", "Team"]);
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("has no frontend/")
            && stderr(&refused).contains("--backend-only"),
        "a full-stack run in an app with no frontend must name the flag: {}",
        stderr(&refused),
    );

    let model = scaffold(&app, &["Invoice", "Team", "--backend-only"]);
    assert!(
        model.status.success(),
        "a backend-only model in an app with no frontend failed: {}",
        stderr(&model),
    );
    assert!(app.join("backend/src/invoices/model.rs").is_file());
    assert!(
        stdout(&model).contains("frontend/src/roles.generated.ts"),
        "the roles module it could not regenerate must be named: {}",
        stdout(&model),
    );
    assert!(!app.join("frontend").exists(), "nothing creates a frontend");

    let field = scaffold_field(&app, &["Invoice", "due_date:date_field", "--backend-only"]);
    assert!(field.status.success(), "{}", stderr(&field));
    assert!(read(&app.join("backend/src/invoices/model.rs")).contains("pub due_date:"));

    std::fs::remove_dir_all(&app).expect("scratch directories are removable");
}

/// Full-stack and backend-only runs mix in one application, and a full-stack
/// run that would import from, or insert into, pages a backend-only model never
/// had stops before writing anything and names the flag.
#[test]
fn a_full_stack_run_refuses_what_a_backend_only_model_lacks() {
    let app = copy_starter("mixed");

    let project = scaffold(&app, &["Project", "Team", "name:text_field"]);
    assert!(project.status.success(), "{}", stderr(&project));
    let tag = scaffold(&app, &["Tag", "Team", "name:text_field", "--backend-only"]);
    assert!(tag.status.success(), "{}", stderr(&tag));
    let project_form = read(&app.join("frontend/src/components/ProjectForm.tsx"));

    // A full-stack join's route module imports its target's, which Tag lacks.
    let join = scaffold_join(
        &app,
        &[
            "ProjectTag",
            "project_id{class_name=Project}",
            "tag_id{class_name=Tag}",
        ],
    );
    assert!(!join.status.success());
    assert!(
        stderr(&join).contains("frontend/src/api/routes/tagRoutes.ts is missing")
            && stderr(&join).contains("--backend-only"),
        "a full-stack join to a backend-only target must refuse: {}",
        stderr(&join),
    );
    assert!(!app.join("backend/src/project_tags").exists());

    // Backend-only, the join goes through; a full-stack association over it
    // would import the join's route module, so it refuses.
    let join = scaffold_join(
        &app,
        &[
            "ProjectTag",
            "project_id{class_name=Project}",
            "tag_id{class_name=Tag}",
            "--backend-only",
        ],
    );
    assert!(join.status.success(), "{}", stderr(&join));
    let association = scaffold_field(&app, &["Project", "tag_ids:super_select{class_name=Tag}"]);
    assert!(!association.status.success());
    assert!(
        stderr(&association).contains("projectTagRoutes.ts is missing"),
        "a full-stack association over a backend-only join must refuse: {}",
        stderr(&association),
    );
    assert_eq!(
        read(&app.join("frontend/src/components/ProjectForm.tsx")),
        project_form,
        "the refused run must leave the form alone",
    );

    // A full-stack field on a backend-only model writes nothing at all.
    let field = scaffold_field(&app, &["Tag", "color:text_field"]);
    assert!(!field.status.success());
    assert!(
        stderr(&field).contains("Tag was scaffolded without its pages"),
        "{}",
        stderr(&field),
    );
    assert!(!read(&app.join("backend/src/tags/model.rs")).contains("pub color:"));

    // A full-stack model nested under a backend-only parent has no page to
    // attach to, and is told so rather than to scaffold the parent again.
    let nested = scaffold(&app, &["Label", "Tag,Team", "name:text_field"]);
    assert!(!nested.status.success());
    assert!(
        stderr(&nested).contains("frontend/src/pages/TagPage.tsx is missing")
            && stderr(&nested).contains("--backend-only"),
        "{}",
        stderr(&nested),
    );
    assert!(!app.join("backend/src/labels").exists());

    // A backend-only field names only the table its model's depth has.
    let field = scaffold_field(&app, &["Project", "priority:text_field", "--backend-only"]);
    assert!(field.status.success(), "{}", stderr(&field));
    let printed = stdout(&field);
    assert!(
        printed.contains("frontend/src/pages/ProjectsPage.tsx"),
        "{printed}"
    );
    assert!(!printed.contains("ProjectsSection.tsx"), "{printed}");

    std::fs::remove_dir_all(&app).expect("scratch directories are removable");
}

#[test]
fn arguments_and_locations_are_rejected_with_a_reason() {
    let app = copy_starter("rejections");

    // Three parents is one more than the living templates prove.
    let deep = scaffold(&app, &["Task", "Note,Goal,Project,Team"]);
    assert!(!deep.status.success());
    assert!(
        stderr(&deep).contains("<GrandParent>,Team"),
        "a fourth level must name the depths that exist: {}",
        stderr(&deep),
    );

    let repeated = scaffold(&app, &["Task", "Goal,Goal,Team"]);
    assert!(!repeated.status.success());
    assert!(stderr(&repeated).contains("appears twice"));

    let unowned = scaffold(&app, &["Task", "Project"]);
    assert!(!unowned.status.success());
    assert!(stderr(&unowned).contains("must end in `Team`"));

    let orphan = scaffold(&app, &["Task", "Missing,Team"]);
    assert!(!orphan.status.success());
    assert!(
        stderr(&orphan).contains("frontend/src/pages/MissingPage.tsx is missing"),
        "a nested model needs its parent's page to attach to: {}",
        stderr(&orphan),
    );

    let unsupported = scaffold(&app, &["Task", "Team", "shade:color_picker"]);
    assert!(!unsupported.status.success());
    assert!(
        stderr(&unsupported).contains("text_field, text_area, number_field, boolean, date_field"),
        "the supported types must be listed: {}",
        stderr(&unsupported),
    );

    // Nothing was written by any refused run.
    assert!(!app.join("backend/src/tasks").exists());

    // Outside an application, the command says so and names what it looks for.
    let outside = Command::new(ANUBIS)
        .args(["scaffold", "model", "Task", "Team"])
        .current_dir(app.parent().expect("the scratch root exists"))
        .output()
        .expect("the anubis binary runs");
    assert!(!outside.status.success());
    assert!(
        stderr(&outside).contains("config/roles.yml"),
        "unexpected error: {}",
        stderr(&outside),
    );

    std::fs::remove_dir_all(&app).expect("scratch directories are removable");
}

/// A field added to a model that already exists reaches every artifact, and
/// the artifacts a scaffolded model carries are the ones that receive it.
#[test]
fn a_field_added_later_reaches_every_artifact() {
    let app = copy_starter("field");

    let output = scaffold(&app, &["Project", "Team", "name:text_field"]);
    assert!(
        output.status.success(),
        "scaffolding Project failed: {}",
        stderr(&output),
    );

    let output = scaffold_field(&app, &["Project", "priority:text_field"]);
    assert!(
        output.status.success(),
        "scaffolding the field failed: {}",
        stderr(&output),
    );

    // A timestamped migration adds the column, and gives it back.
    let added = migration(&app, "_add_priority_to_projects");
    assert_eq!(
        read(&added.join("up.sql")).trim(),
        "ALTER TABLE projects ADD COLUMN priority TEXT;",
    );
    assert_eq!(
        read(&added.join("down.sql")).trim(),
        "ALTER TABLE projects DROP COLUMN priority;",
    );

    // The column joins the model's own table block, above the timestamps the
    // database maintains, and no other model's block moves.
    let schema = read(&app.join("backend/src/schema.rs"));
    assert!(
        schema.contains("        priority -> Nullable<Text>,\n        created_at -> Timestamptz,"),
        "{schema}",
    );
    assert_eq!(schema.matches("priority ->").count(), 1);

    // The backend: record, insertable, changeset, the emptiness test, both
    // request bodies, both normalizations, and both struct literals.
    let model = read(&app.join("backend/src/projects/model.rs"));
    assert!(model.contains("pub priority: Option<String>,"), "{model}");
    assert!(model.contains("pub priority: Option<&'a str>,"));
    assert!(model.contains("pub priority: Option<Option<String>>,"));
    assert!(model.contains("if self.priority.is_some() {"));

    let routes = read(&app.join("backend/src/projects/routes.rs"));
    assert_eq!(
        routes.matches("priority: Option<String>,").count(),
        2,
        "both request bodies carry the field: {routes}",
    );
    assert!(routes.contains("let priority = optional_text(body.priority.as_deref());"));
    assert!(routes.contains(".map(str::trim)"), "{routes}");
    assert_eq!(
        routes.matches("        priority,\n").count(),
        2,
        "the insertable and the changeset both take the value: {routes}",
    );

    // The generated test asserts the column through the create and the update.
    let test = read(&app.join("backend/tests/projects_flow.rs"));
    assert!(test.contains("\"priority\": \"Alpha\","), "{test}");
    assert!(test.contains("assert_eq!(body[\"project\"][\"priority\"], json!(\"Alpha\"));"));
    assert!(test.contains("\"priority\": \"Beta\","));
    assert!(test.contains("assert_eq!(body[\"project\"][\"priority\"], json!(\"Beta\"));"));

    // The frontend: wire type, both request types, the form, and the table.
    let api = read(&app.join("frontend/src/api/routes/projectRoutes.ts"));
    assert!(api.contains("  priority: string | null\n"), "{api}");
    assert_eq!(api.matches("priority?: string").count(), 2);

    let form = read(&app.join("frontend/src/components/ProjectForm.tsx"));
    assert!(form.contains("priority: z.string(),"), "{form}");
    assert!(form.contains("priority: editing?.priority ?? '',"));
    assert!(form.contains("priority: data.priority.trim(),"));
    assert!(form.contains("name='priority'"));
    assert!(form.contains("label={t('projects.fields.priority')}"));

    let list = read(&app.join("frontend/src/pages/ProjectsPage.tsx"));
    assert!(list.contains("t('projects.fields.priority')"), "{list}");
    assert!(list.contains("project.priority"));

    let show = read(&app.join("frontend/src/pages/ProjectPage.tsx"));
    assert!(show.contains("record?.priority"), "{show}");

    let locale = read(&app.join("frontend/src/locales/models/projects.en-US.json"));
    assert!(locale.contains("\"priority\": \"Priority\""), "{locale}");
    assert!(locale.contains("\"priorityHelp\": \"Priority of the project.\""));
    serde_json::from_str::<serde_json::Value>(&locale).expect("the locale file stays valid JSON");

    // The same field twice refuses, and says why.
    let again = scaffold_field(&app, &["Project", "priority:text_field"]);
    assert!(!again.status.success(), "a repeated field must refuse");
    assert!(
        stderr(&again).contains("already has a `priority` column"),
        "unexpected error: {}",
        stderr(&again),
    );

    // A model that was never scaffolded is named, with the file looked for.
    let missing = scaffold_field(&app, &["Ghost", "note:text_field"]);
    assert!(!missing.status.success());
    assert!(
        stderr(&missing).contains("backend/src/ghosts/model.rs"),
        "unexpected error: {}",
        stderr(&missing),
    );

    std::fs::remove_dir_all(&app).expect("scratch directories are removable");
}

/// A file a developer customized past its anchor is named, and nothing is
/// written: this is the contract that makes anchors worth keeping.
#[test]
fn a_deleted_anchor_stops_the_run_and_names_itself() {
    let app = copy_starter("anchors");

    let output = scaffold(&app, &["Project", "Team", "name:text_field"]);
    assert!(output.status.success(), "{}", stderr(&output));

    let form = app.join("frontend/src/components/ProjectForm.tsx");
    let customized = read(&form).replace("    {/* 🐺 anubis:form-fields */}\n", "");
    std::fs::write(&form, &customized).expect("the copied form is writable");

    let output = scaffold_field(&app, &["Project", "priority:text_field"]);
    assert!(!output.status.success(), "a missing anchor must refuse");
    let message = stderr(&output);
    assert!(
        message.contains("frontend/src/components/ProjectForm.tsx"),
        "the message must name the file: {message}",
    );
    assert!(
        message.contains("🐺 anubis:form-fields"),
        "the message must name the anchor: {message}",
    );
    assert!(message.contains("restore the anchor"), "{message}");

    // The run is planned before it writes, so nothing landed anywhere.
    assert!(
        !read(&app.join("backend/src/schema.rs")).contains("priority ->"),
        "a refused run must not touch the schema",
    );
    assert!(
        !read(&app.join("backend/src/projects/model.rs")).contains("priority"),
        "a refused run must not touch the model",
    );
    assert!(
        std::fs::read_dir(app.join("backend/migrations"))
            .expect("the migrations directory is readable")
            .filter_map(Result::ok)
            .all(|entry| !entry.file_name().to_string_lossy().contains("priority")),
        "a refused run must not write a migration",
    );

    std::fs::remove_dir_all(&app).expect("scratch directories are removable");
}

/// A shell that still writes its links as JSX carries the navigation anchor as
/// a JSX comment, where the object literal a scaffold now writes cannot go: the
/// run names the move instead of leaving a shell that no longer compiles.
#[test]
fn a_shell_with_jsx_navigation_is_refused_by_name() {
    let app = copy_starter("jsx-nav");

    let shell_path = app.join("frontend/src/components/AppShell.tsx");
    let shell = read(&shell_path).replace("// 🐺 anubis:nav", "{/* 🐺 anubis:nav */}");
    std::fs::write(&shell_path, &shell).expect("the copied shell is writable");

    let output = scaffold(&app, &["Project", "Team", "name:text_field"]);
    assert!(
        !output.status.success(),
        "a JSX navigation anchor must refuse"
    );
    let message = stderr(&output);
    assert!(
        message.contains("frontend/src/components/AppShell.tsx"),
        "the message must name the file: {message}",
    );
    assert!(
        message.contains("navLinks"),
        "the message must name the array the links move into: {message}",
    );
    assert!(
        message.contains("docs/scaffolding.md#a-shell-that-writes-its-links-as-jsx"),
        "the message must link the steps, which a stamped application has no copy of: {message}",
    );

    // The run is planned before it writes, so nothing landed anywhere.
    assert_eq!(
        read(&shell_path),
        shell,
        "a refused run must not touch the shell"
    );
    assert!(
        !app.join("backend/src/projects").exists(),
        "a refused run must not stamp the model",
    );
    let migrations: Vec<String> = std::fs::read_dir(app.join("backend/migrations"))
        .expect("the migrations directory is readable")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !migrations
            .iter()
            .any(|name| name.ends_with("_create_projects")),
        "a refused run must not write a migration: {migrations:?}",
    );

    std::fs::remove_dir_all(&app).expect("scratch directories are removable");
}

/// Every field type reaches the artifacts a `scaffold model` run stamps, with
/// no leftover manual work, which is the gap this generator closed.
#[test]
fn every_field_type_is_wired_by_scaffold_model() {
    let app = copy_starter("field-types");

    let output = scaffold(
        &app,
        &[
            "Ticket",
            "Team",
            "urgency:number_field",
            "archived:boolean",
            "due_date:date_field",
        ],
    );
    assert!(
        output.status.success(),
        "scaffolding Ticket failed: {}",
        stderr(&output),
    );
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("TODO"),
        "the run must promise no manual work",
    );

    // A boolean is the one type that is NOT NULL, because it has a default.
    let up = read(&migration(&app, "_create_tickets").join("up.sql"));
    assert!(up.contains("urgency INTEGER,"), "{up}");
    assert!(up.contains("archived BOOLEAN NOT NULL DEFAULT false,"));
    assert!(up.contains("due_date DATE,"));

    let model = read(&app.join("backend/src/tickets/model.rs"));
    assert!(model.contains("pub urgency: Option<i32>,"), "{model}");
    assert!(model.contains("pub archived: bool,"));
    assert!(model.contains("pub due_date: Option<chrono::NaiveDate>,"));
    assert!(model.contains("pub archived: Option<bool>,"));

    let routes = read(&app.join("backend/src/tickets/routes.rs"));
    assert!(
        routes.contains("archived: body.archived.unwrap_or(false),"),
        "{routes}",
    );
    assert!(routes.contains("let urgency = body.urgency.map(Some);"));

    let form = read(&app.join("frontend/src/components/TicketForm.tsx"));
    assert!(form.contains("NumberField,"), "{form}");
    assert!(form.contains("BooleanField,"));
    assert!(form.contains("DateField,"));
    assert!(form.contains("urgency: z.number().nullable(),"));
    assert!(form.contains("archived: z.boolean(),"));
    assert!(form.contains("due_date: z.string().nullable(),"));
    assert!(!form.contains("TODO"), "no manual work is left behind");

    let api = read(&app.join("frontend/src/api/routes/ticketRoutes.ts"));
    assert!(api.contains("  urgency: number | null\n"), "{api}");
    assert!(api.contains("  archived: boolean\n"));
    assert!(api.contains("archived?: boolean"));

    let locale = read(&app.join("frontend/src/locales/models/tickets.en-US.json"));
    assert!(locale.contains("\"dueDate\": \"Due date\""), "{locale}");
    // A column may share a name with the model's own strings, which is why
    // field strings live in their own object.
    assert_eq!(locale.matches("\"title\":").count(), 1);
    serde_json::from_str::<serde_json::Value>(&locale).expect("the locale file stays valid JSON");

    std::fs::remove_dir_all(&app).expect("scratch directories are removable");
}

/// A join and the association that reads through it, end to end.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one join and its association inspected artifact by artifact"
)]
fn a_join_carries_an_association_between_two_team_owned_models() {
    let app = copy_starter("join");

    for model in ["Project", "Tag"] {
        let output = scaffold(&app, &[model, "Team", "name:text_field"]);
        assert!(
            output.status.success(),
            "scaffolding {model} failed: {}",
            stderr(&output),
        );
    }

    let output = scaffold_join(
        &app,
        &[
            "AppliedTag",
            "project_id{class_name=Project}",
            "tag_id{class_name=Tag}",
        ],
    );
    assert!(
        output.status.success(),
        "scaffolding the join failed: {}",
        stderr(&output),
    );

    for expected in [
        "backend/src/applied_tags/mod.rs",
        "backend/src/applied_tags/model.rs",
        "backend/src/applied_tags/routes.rs",
        "backend/tests/applied_tags_flow.rs",
        "frontend/src/api/routes/appliedTagRoutes.ts",
    ] {
        assert!(app.join(expected).is_file(), "missing {expected}");
    }
    // A join is infrastructure, not a resource: it takes no permissions.
    let roles = read(&app.join("config/roles.yml"));
    assert!(!roles.contains("AppliedTag"), "{roles}");

    // The migration carries both cascades, the pair's uniqueness, and the trigger.
    let up = read(&migration(&app, "_create_applied_tags").join("up.sql"));
    assert!(
        up.contains("project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE"),
        "{up}",
    );
    assert!(up.contains("tag_id UUID NOT NULL REFERENCES tags(id) ON DELETE CASCADE"));
    assert!(up.contains("UNIQUE (project_id, tag_id)"));
    assert!(up.contains("CREATE TRIGGER set_updated_at BEFORE UPDATE ON applied_tags"));

    // The schema joins both ways, and both pairs may share a query.
    let schema = read(&app.join("backend/src/schema.rs"));
    assert!(schema.contains("    applied_tags (id) {"), "{schema}");
    assert!(schema.contains("diesel::joinable!(applied_tags -> projects (project_id));"));
    assert!(schema.contains("diesel::joinable!(applied_tags -> tags (tag_id));"));
    assert!(
        schema.contains("diesel::allow_tables_to_appear_in_same_query!(projects, applied_tags);")
    );
    assert!(schema.contains("diesel::allow_tables_to_appear_in_same_query!(tags, applied_tags);"));

    // The join declares itself, so the field scaffolder can find it by pair.
    let model = read(&app.join("backend/src/applied_tags/model.rs"));
    assert!(
        model.contains("pub const JOIN: [&str; 3] = [\"AppliedTag\", \"Project\", \"Tag\"];"),
        "{model}",
    );
    assert!(model.contains("pub async fn valid_tags("));
    assert!(model.contains("pub async fn tag_ids_by_project("));
    for token in TEMPLATE_TOKENS.into_iter().chain(JOIN_TEMPLATE_TOKENS) {
        assert!(
            !model.contains(token),
            "the join model still contains `{token}`"
        );
    }

    // The association itself lands on the owning side.
    let output = scaffold_field(&app, &["Project", "tag_ids:super_select{class_name=Tag}"]);
    assert!(
        output.status.success(),
        "scaffolding the association failed: {}",
        stderr(&output),
    );
    // It declares no column, so it writes no migration and no schema entry.
    assert!(
        std::fs::read_dir(app.join("backend/migrations"))
            .expect("the migrations directory is readable")
            .filter_map(Result::ok)
            .all(|entry| !entry.file_name().to_string_lossy().contains("tag_ids")),
        "an association writes no migration",
    );
    assert!(
        !read(&app.join("backend/src/schema.rs")).contains("tag_ids ->"),
        "an association adds no column",
    );

    let routes = read(&app.join("backend/src/projects/routes.rs"));
    assert_eq!(
        routes.matches("tag_ids: Option<Vec<Uuid>>,").count(),
        2,
        "both request bodies carry the association: {routes}",
    );
    assert_eq!(
        routes
            .matches("crate::applied_tags::AppliedTag::replace_all(")
            .count(),
        2,
        "create and update both reconcile: {routes}",
    );
    assert!(routes.contains("AppliedTag::tag_ids_by_project("));
    assert!(routes.contains("    tag_ids: Vec<Uuid>,"), "{routes}");

    let api = read(&app.join("frontend/src/api/routes/projectRoutes.ts"));
    assert!(api.contains("  tag_ids: string[]\n"), "{api}");
    assert_eq!(api.matches("tag_ids?: string[]").count(), 2);

    let form = read(&app.join("frontend/src/components/ProjectForm.tsx"));
    assert!(form.contains("SuperSelectField,"), "{form}");
    assert!(form.contains("import { useAppliedTagOptions } from '../api/routes/appliedTagRoutes'"));
    assert!(form.contains("const tagOptions = useAppliedTagOptions(props.teamId)"));
    assert!(form.contains("options={tagOptions}"));
    assert!(form.contains("tag_ids: editing?.tag_ids ?? [],"));

    let locale = read(&app.join("frontend/src/locales/models/projects.en-US.json"));
    assert!(locale.contains("\"tagIds\": \"Tags\""), "{locale}");
    serde_json::from_str::<serde_json::Value>(&locale).expect("the locale file stays valid JSON");

    // The same association twice refuses, and a pair is joined only once.
    let again = scaffold_field(&app, &["Project", "tag_ids:super_select{class_name=Tag}"]);
    assert!(
        !again.status.success(),
        "a repeated association must refuse"
    );
    assert!(
        stderr(&again).contains("already carries the `tag_ids` association"),
        "unexpected error: {}",
        stderr(&again),
    );
    let twice = scaffold_join(
        &app,
        &[
            "TaggedProject",
            "project_id{class_name=Project}",
            "tag_id{class_name=Tag}",
        ],
    );
    assert!(
        !twice.status.success(),
        "a second join for a pair must refuse"
    );
    assert!(
        stderr(&twice).contains("`AppliedTag` already links"),
        "unexpected error: {}",
        stderr(&twice),
    );

    std::fs::remove_dir_all(&app).expect("scratch directories are removable");
}

/// A join needs two team-owned models, and an association needs a join.
#[test]
fn join_and_association_arguments_are_rejected_with_a_reason() {
    let app = copy_starter("join-rejections");

    let output = scaffold(&app, &["Project", "Team", "name:text_field"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let output = scaffold(&app, &["Goal", "Project,Team", "name:text_field"]);
    assert!(output.status.success(), "{}", stderr(&output));

    // A side that does not exist names the command that would create it.
    let missing = scaffold_join(
        &app,
        &[
            "AppliedTag",
            "project_id{class_name=Project}",
            "tag_id{class_name=Tag}",
        ],
    );
    assert!(!missing.status.success());
    assert!(
        stderr(&missing).contains("anubis scaffold model Tag Team"),
        "unexpected error: {}",
        stderr(&missing),
    );

    // A side owned through a parent is refused, pointing at the roadmap.
    let nested = scaffold_join(
        &app,
        &[
            "AppliedGoal",
            "project_id{class_name=Project}",
            "goal_id{class_name=Goal}",
        ],
    );
    assert!(!nested.status.success());
    assert!(
        stderr(&nested).contains("not owned directly by a team"),
        "unexpected error: {}",
        stderr(&nested),
    );

    // An association with no join names the join command that would back it.
    let unjoined = scaffold_field(&app, &["Project", "goal_ids:super_select{class_name=Goal}"]);
    assert!(!unjoined.status.success());
    assert!(
        stderr(&unjoined)
            .contains("anubis scaffold join <JoinModel> project_id{class_name=Project}"),
        "unexpected error: {}",
        stderr(&unjoined),
    );

    // And `scaffold model` refuses either association outright: both reach a
    // model that cannot exist yet.
    for argument in [
        "tag_ids:super_select{class_name=Tag}",
        "lead_id:super_select{class_name=TeamMembership}",
    ] {
        let at_model_time = scaffold(&app, &["Ticket", "Team", argument]);
        assert!(!at_model_time.status.success());
        assert!(
            stderr(&at_model_time).contains("anubis scaffold field"),
            "unexpected error: {}",
            stderr(&at_model_time),
        );
    }

    assert!(!app.join("backend/src/applied_tags").exists());
    std::fs::remove_dir_all(&app).expect("scratch directories are removable");
}

/// Bullet Train's signature assignment, and its application-model twin.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one field, and every artifact it reaches, read in one place"
)]
fn a_belongs_to_assigns_one_record_through_a_foreign_key() {
    let app = copy_starter("belongs-to");

    let output = scaffold(&app, &["Project", "Team", "name:text_field"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let output = scaffold(&app, &["Tag", "Team", "name:text_field"]);
    assert!(output.status.success(), "{}", stderr(&output));

    let output = scaffold_field(
        &app,
        &["Project", "lead_id:super_select{class_name=TeamMembership}"],
    );
    assert!(output.status.success(), "{}", stderr(&output));

    // A real column: nullable, indexed, and cleared rather than blocking when
    // the membership it points at goes.
    let added = migration(&app, "_add_lead_id_to_projects");
    let up = read(&added.join("up.sql"));
    assert!(
        up.contains("ADD COLUMN lead_id UUID REFERENCES team_memberships (id) ON DELETE SET NULL;"),
        "up.sql: {up}",
    );
    assert!(up.contains("CREATE INDEX projects_lead_id_index ON projects (lead_id);"));
    assert_eq!(
        read(&added.join("down.sql")).trim(),
        "ALTER TABLE projects DROP COLUMN lead_id;",
    );

    let schema = read(&app.join("backend/src/schema.rs"));
    assert!(schema.contains("lead_id -> Nullable<Uuid>,"), "{schema}");

    // The model owns the scope and the labels, through the framework's roster
    // rather than through a Diesel join no application crate may declare.
    let model = read(&app.join("backend/src/projects/model.rs"));
    assert!(model.contains("pub lead_id: Option<Uuid>,"), "{model}");
    assert!(model.contains("pub lead_id: Option<Option<Uuid>>,"));
    assert!(model.contains("pub async fn valid_leads("));
    assert!(model.contains("TeamMembership::valid_for_team(connection, team_id)"));
    assert!(model.contains("pub async fn lead_labels("));
    assert_anchored(
        &model,
        "🐺 anubis:model-methods",
        "pub async fn lead_labels(",
    );

    // The options endpoint, the check both writes run, and the joined label.
    let routes = read(&app.join("backend/src/projects/routes.rs"));
    assert!(
        routes.contains("\"/teams/{team_id}/projects/options/lead\""),
        "{routes}",
    );
    assert!(routes.contains("async fn lead_options("));
    assert!(routes.contains("async fn require_valid_lead("));
    assert!(routes.contains("deserialize_with = \"anubis::http::absent_or_null\""));
    assert!(routes.contains("lead_label: Option<String>,"));
    assert!(routes.contains("Project::lead_labels("));
    assert_anchored(
        &routes,
        "🐺 anubis:handlers",
        "async fn require_valid_lead(",
    );

    // The narrative proves the whole assignment against a real Postgres.
    let narrative = read(&app.join("backend/tests/projects_flow.rs"));
    assert!(
        narrative.contains("/account/teams/{team_id}/projects/options/lead"),
        "{narrative}",
    );
    assert!(narrative.contains("assert_eq!(body[\"project\"][\"lead_id\"], json!(null));"));
    assert!(narrative.contains("assert_eq!(status, StatusCode::BAD_REQUEST);"));

    // The frontend reads the label and writes the id.
    let wire = read(&app.join("frontend/src/api/routes/projectRoutes.ts"));
    assert!(wire.contains("lead_id: string | null"), "{wire}");
    assert!(wire.contains("lead_label: string | null"));
    assert!(wire.contains("export function listProjectLeadOptions(teamId: string) {"));
    assert!(wire.contains("teams/${teamId}/projects/options/lead"));

    let form = read(&app.join("frontend/src/components/ProjectForm.tsx"));
    assert!(form.contains("  useFieldOptions,\n"), "{form}");
    assert!(form.contains("const leadOptions = useFieldOptions("));
    assert!(form.contains("name='lead_id'"));
    assert!(!form.contains("isMultiple"), "a belongs_to is one record");

    let locale = read(&app.join("frontend/src/locales/models/projects.en-US.json"));
    assert!(locale.contains("\"leadId\": \"Lead\""), "{locale}");

    // The same field against an application model reads that model's table,
    // and offering its records is a read on it.
    let output = scaffold_field(
        &app,
        &[
            "Project",
            "owner_id:super_select{\"class_name=Tag,source=team.tags\"}",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let model = read(&app.join("backend/src/projects/model.rs"));
    assert!(model.contains("use crate::schema::tags;"), "{model}");
    assert!(model.contains("tags::team_id.eq(team_id)"));
    let routes = read(&app.join("backend/src/projects/routes.rs"));
    assert!(routes.contains("member.require(Action::Read, crate::tags::MODEL)?;"));

    // A target this application does not own names the command that makes it.
    let missing = scaffold_field(
        &app,
        &["Project", "sponsor_id:super_select{class_name=Sponsor}"],
    );
    assert!(!missing.status.success());
    assert!(
        stderr(&missing).contains("anubis scaffold model Sponsor Team"),
        "unexpected error: {}",
        stderr(&missing),
    );

    // A source the generator cannot write a query for is refused by name.
    let unknown = scaffold_field(
        &app,
        &[
            "Project",
            "owner_id:super_select{\"class_name=Tag,source=Tag.all\"}",
        ],
    );
    assert!(!unknown.status.success());
    assert!(
        stderr(&unknown).contains("source=team.tags"),
        "unexpected error: {}",
        stderr(&unknown),
    );

    // And a column the model already carries is never redefined.
    let repeat = scaffold_field(
        &app,
        &["Project", "lead_id:super_select{class_name=TeamMembership}"],
    );
    assert!(!repeat.status.success());
    assert!(
        stderr(&repeat).contains("already has a `lead_id` column"),
        "unexpected error: {}",
        stderr(&repeat),
    );

    std::fs::remove_dir_all(&app).expect("scratch directories are removable");
}

/// A whole incoming-webhook receiver, from the provider's POST to the job.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scaffold run inspected artifact by artifact"
)]
fn a_webhook_receiver_stores_a_providers_events_and_queues_the_work() {
    let app = copy_starter("webhook");

    let output = scaffold_webhook(&app, &["Stripe"]);
    assert!(
        output.status.success(),
        "scaffolding the receiver failed: {}",
        stderr(&output),
    );

    for expected in [
        "backend/src/stripe_webhooks/mod.rs",
        "backend/src/stripe_webhooks/model.rs",
        "backend/src/stripe_webhooks/routes.rs",
        "backend/src/stripe_webhooks/job.rs",
        "backend/tests/stripe_webhooks_flow.rs",
    ] {
        assert!(app.join(expected).is_file(), "missing {expected}");
    }
    // A receiver has no UI: a provider posts to it, and nobody browses it.
    assert!(
        !app.join("frontend/src/api/routes/stripeWebhookRoutes.ts")
            .exists()
    );
    // And no permissions, because the caller is not a team member.
    let roles = read(&app.join("config/roles.yml"));
    assert!(!roles.contains("StripeWebhook"), "{roles}");

    // The table stores the request whole, and belongs to no team: a provider
    // posting an event is not signed in and names nobody.
    let up = read(&migration(&app, "_create_stripe_webhooks").join("up.sql"));
    assert!(up.contains("CREATE TABLE stripe_webhooks ("), "{up}");
    assert!(up.contains("payload JSONB NOT NULL,"));
    assert!(up.contains("headers JSONB NOT NULL,"));
    assert!(up.contains("verified BOOLEAN NOT NULL DEFAULT false,"));
    assert!(up.contains("processed_at TIMESTAMPTZ,"));
    assert!(up.contains("CREATE TRIGGER set_updated_at BEFORE UPDATE ON stripe_webhooks"));
    assert!(
        !up.contains("team_id"),
        "a provider webhook is not team-owned"
    );
    assert_eq!(
        read(&migration(&app, "_create_stripe_webhooks").join("down.sql")).trim(),
        "DROP TABLE stripe_webhooks;",
    );

    let schema = read(&app.join("backend/src/schema.rs"));
    assert!(schema.contains("    stripe_webhooks (id) {"), "{schema}");
    assert!(
        !schema.contains("diesel::joinable!(stripe_webhooks"),
        "a received webhook points at nothing yet: {schema}",
    );
    assert_anchored(&schema, "🐺 anubis:tables", "stripe_webhooks (id) {");

    // The endpoint hangs off the provider's own name, verifies with the
    // framework's HMAC primitive, and reads its secret from the environment.
    let routes = read(&app.join("backend/src/stripe_webhooks/routes.rs"));
    assert!(routes.contains("\"/stripe\""), "{routes}");
    assert!(routes.contains("pub const SIGNING_SECRET_VAR: &str = \"STRIPE_WEBHOOK_SECRET\";"));
    assert!(routes.contains("anubis::webhooks::signature::verify_hmac_sha256("));
    assert!(routes.contains("pub fn verify_signature("));
    assert!(routes.contains("really came from Stripe"), "{routes}");

    // The job is queued with the row and named after the model it processes.
    let job = read(&app.join("backend/src/stripe_webhooks/job.rs"));
    assert!(
        job.contains("const KIND: &'static str = \"stripe_webhook.process\";"),
        "{job}",
    );
    assert!(job.contains("pub struct ProcessStripeWebhook {"));
    assert!(
        job.contains("async fn act_on("),
        "the stub to fill in: {job}"
    );

    // Both mounts land above their own anchors, in the application's own
    // composition functions.
    let library = read(&app.join("backend/src/lib.rs"));
    assert!(library.contains("pub mod stripe_webhooks;"), "{library}");
    assert!(library.contains("router = router.merge(stripe_webhooks::router(pool.clone()));"));
    assert!(library.contains("worker = stripe_webhooks::register_jobs(pool, worker);"));
    assert_anchored(
        &library,
        "🐺 anubis:webhook-routes",
        "merge(stripe_webhooks::router",
    );
    assert_anchored(&library, "🐺 anubis:jobs", "stripe_webhooks::register_jobs");

    // No template name survives anywhere in the generated files.
    for generated in [
        "backend/src/stripe_webhooks/mod.rs",
        "backend/src/stripe_webhooks/model.rs",
        "backend/src/stripe_webhooks/routes.rs",
        "backend/src/stripe_webhooks/job.rs",
        "backend/tests/stripe_webhooks_flow.rs",
    ] {
        let contents = read(&app.join(generated));
        for token in WEBHOOK_TEMPLATE_TOKENS {
            assert!(
                !contents.contains(token),
                "{generated} still contains `{token}`",
            );
        }
    }

    // A second run for the same provider refuses, and leaves the first alone.
    let rerun = scaffold_webhook(&app, &["Stripe"]);
    assert!(!rerun.status.success(), "a repeat provider must refuse");
    assert!(
        stderr(&rerun).contains("already receives Stripe webhooks"),
        "unexpected error: {}",
        stderr(&rerun),
    );
    assert_eq!(
        read(&app.join("backend/src/lib.rs"))
            .matches("pub mod stripe_webhooks;")
            .count(),
        1,
        "a refused run must not touch the shared files",
    );

    // Naming the model instead of the provider is refused by name.
    let suffixed = scaffold_webhook(&app, &["StripeWebhook"]);
    assert!(!suffixed.status.success());
    assert!(
        stderr(&suffixed).contains("name the provider, not the model"),
        "unexpected error: {}",
        stderr(&suffixed),
    );

    std::fs::remove_dir_all(&app).expect("scratch directories are removable");
}

/// Runs `anubis scaffold model` inside `app`.
fn scaffold(app: &Path, arguments: &[&str]) -> Output {
    Command::new(ANUBIS)
        .args(["scaffold", "model"])
        .args(arguments)
        .current_dir(app)
        .output()
        .expect("the anubis binary runs")
}

/// Runs `anubis scaffold join` inside `app`.
fn scaffold_join(app: &Path, arguments: &[&str]) -> Output {
    Command::new(ANUBIS)
        .args(["scaffold", "join"])
        .args(arguments)
        .current_dir(app)
        .output()
        .expect("the anubis binary runs")
}

/// Runs `anubis scaffold webhook` inside `app`.
fn scaffold_webhook(app: &Path, arguments: &[&str]) -> Output {
    Command::new(ANUBIS)
        .args(["scaffold", "webhook"])
        .args(arguments)
        .current_dir(app)
        .output()
        .expect("the anubis binary runs")
}

/// Runs `anubis scaffold field` inside `app`.
fn scaffold_field(app: &Path, arguments: &[&str]) -> Output {
    Command::new(ANUBIS)
        .args(["scaffold", "field"])
        .args(arguments)
        .current_dir(app)
        .output()
        .expect("the anubis binary runs")
}

/// Copies the repository's starter application into a scratch directory.
fn copy_starter(label: &str) -> PathBuf {
    let starter = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../starter"));
    let scratch = std::env::temp_dir()
        .join(format!("anubis-scaffold-{label}-{}", std::process::id()))
        .join("app");
    if scratch.exists() {
        std::fs::remove_dir_all(&scratch).expect("scratch directories are removable");
    }
    copy_tree(&starter, &scratch);
    scratch
}

fn copy_tree(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination).expect("scratch directories are creatable");
    for entry in std::fs::read_dir(source).expect("the starter tree is readable") {
        let entry = entry.expect("starter entries are readable");
        let name = entry.file_name();
        let name = name.to_str().expect("starter paths are UTF-8");
        let path = entry.path();
        if path.is_dir() {
            if !SKIPPED.contains(&name) {
                copy_tree(&path, &destination.join(name));
            }
        } else {
            std::fs::copy(&path, destination.join(name)).expect("starter files are copyable");
        }
    }
}

/// The migration directory whose name ends in `suffix`.
fn migration(app: &Path, suffix: &str) -> PathBuf {
    let migrations = app.join("backend/migrations");
    std::fs::read_dir(&migrations)
        .expect("the migrations directory is readable")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(suffix))
        })
        .unwrap_or_else(|| {
            panic!(
                "no migration ending in {suffix} under {}",
                migrations.display()
            )
        })
}

/// Asserts `addition` sits above `anchor`, which is what keeps a file
/// re-scaffoldable.
fn assert_anchored(contents: &str, anchor: &str, addition: &str) {
    let addition_at = contents
        .find(addition)
        .unwrap_or_else(|| panic!("`{addition}` is missing:\n{contents}"));
    let anchor_at = contents
        .find(anchor)
        .unwrap_or_else(|| panic!("`{anchor}` is missing:\n{contents}"));
    assert!(
        addition_at < anchor_at,
        "`{addition}` must sit above `{anchor}`:\n{contents}",
    );
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}
