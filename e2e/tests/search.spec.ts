import { test, expect } from "@playwright/test";
import { createRepo, readState, seedRepo, uploadFile } from "../helpers/api";

test.beforeAll(async () => {
  const state = readState();
  await seedRepo(state.baseURL, state.adminToken, "search-repo");
});

// seadroid's Pro search path calls GET /api2/search/ with search_repo="all"
// (RepoViewModel.searchPro). The server must treat "all" as a scope keyword,
// not a repo id, or it filters out every repo and returns no results.
test("api2 search with search_repo=all returns matches (seadroid Pro path)", async ({ request }) => {
  const state = readState();
  const res = await request.get("/api2/search/", {
    params: { q: "alpha", search_repo: "all", search_type: "all", page: "1", per_page: "20" },
    headers: { authorization: `Bearer ${state.adminToken}` },
  });
  expect(res.ok()).toBeTruthy();
  const data = await res.json();
  expect(data.total).toBeGreaterThan(0);
  const paths = data.results.map((r: { fullpath: string }) => r.fullpath);
  expect(paths).toContain("/alpha.txt");
});

test("search navigates to the results page", async ({ page }) => {
  await page.goto("/libraries/");
  await page.locator(".js-quick-search").fill("alpha");
  await page.locator(".js-quick-search").press("Enter");
  await page.waitForURL(/\/search\/\?q=alpha/);
});

test("search renders filename matches", async ({ page }) => {
  await page.goto("/search/?q=alpha");
  const results = page.locator("#search-results li");
  await expect(results.first()).toBeVisible();
  await expect(results.locator("a").filter({ hasText: "alpha.txt" }).first()).toBeVisible();
});

test("the search page keeps the standard shell", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto("/search/?q=alpha");
  await expect(page.locator("#search-results li").first()).toBeVisible();
  await expect(page.locator("header .js-quick-search")).toBeVisible();
  await expect(page.locator(".js-repo-filter")).toBeVisible();
  await expect(page.locator("#search-pager")).toBeHidden();
});

test("search with no matches shows the empty state", async ({ page }) => {
  await page.goto("/search/?q=zzz-no-such-file");
  await expect(page.locator("#search-results li")).toHaveCount(0);
  await expect(page.locator("#search-empty")).toBeVisible();
  await expect(page.getByText(/no results/i)).toBeVisible();
});

test("filename-only toggle updates the query", async ({ page }) => {
  await page.goto("/search/?q=alpha");
  await expect(page.locator("#search-results li").first()).toBeVisible();
  await page.locator('input[name="search_filename_only"]').check({ force: true });
  await page.waitForURL(/search_filename_only=true/);
  await expect(page.locator("#search-results li").first()).toBeVisible();
});

test("filters update the list without a full page reload", async ({ page }) => {
  const state = readState();
  const repoId = await createRepo(state.baseURL, state.adminToken, "search-filter-repo");
  await uploadFile(state.baseURL, state.adminToken, repoId, "/", "filteronly.txt", "filteronly text");
  await uploadFile(state.baseURL, state.adminToken, repoId, "/", "filteronly.png", "filteronly image");

  await page.goto("/search/?q=filteronly");
  await expect(page.locator("#search-results li")).toHaveCount(2);

  // A file-type change is fetched, not submitted: the URL updates and the list
  // is replaced in place.
  const filtered = page.waitForResponse(
    (response) => response.url().includes("/api2/search/") && response.url().includes("search_ftypes=image"),
  );
  await page.locator('input[name="search_ftypes"][value="image"]').check({ force: true });
  await filtered;
  await expect(page).toHaveURL(/search_ftypes=image/);
  await expect(page.locator("#search-results li")).toHaveCount(1);
  await expect(page.locator("#search-results li a").first()).toHaveText("filteronly.png");

  // Back restores the previous filter state without a document navigation.
  await page.goBack();
  await expect(page.locator("#search-results li")).toHaveCount(2);
});

test("typing shows filename suggestions and Enter selects one", async ({ page }) => {
  await page.route("**/api/search/suggest/**", (route) =>
    route.fulfill({
      json: {
        suggestions: [
          {
            text: "project-plan.md",
            kind: "file",
            repo_id: "repo-1",
            repo_name: "Docs",
            fullpath: "/project-plan.md",
          },
        ],
      },
    })
  );
  await page.goto("/search/");
  await page.locator(".js-search-input").fill("proj");
  const box = page.locator("#search-suggest");
  await expect(box).toBeVisible();
  await expect(box.locator(".nf-suggest-item")).toHaveCount(1);
  await page.locator(".js-search-input").press("ArrowDown");
  await page.locator(".js-search-input").press("Enter");
  await expect(page).toHaveURL(/\/search\/\?q=project-plan/);
});

test("advanced filters and sort apply in place", async ({ page }) => {
  await page.goto("/search/?q=alpha");
  await expect(page.locator("#search-results li").first()).toBeVisible();

  const timeFiltered = page.waitForResponse(
    (response) => response.url().includes("/api2/search/") && response.url().includes("time_range=day"),
  );
  await page.locator('input[name="time_range"][value="day"]').check({ force: true });
  await timeFiltered;
  await expect(page).toHaveURL(/time_range=day/);
  await expect(page.locator("#search-filters .nf-filter-head .js-search-reset-filters")).toBeVisible();

  const sorted = page.waitForResponse(
    (response) => response.url().includes("/api2/search/") && response.url().includes("sort=modified"),
  );
  await page.selectOption("#search-sort", "modified");
  await sorted;
  await expect(page).toHaveURL(/sort=modified/);
});

test("narrow viewports use the filter sheet with an explicit apply", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/search/?q=alpha");
  await expect(page.locator(".js-quick-search")).toBeVisible();
  await expect(page.locator(".js-filter-toggle")).toBeVisible();
  await expect(page.locator("#search-filters")).toBeHidden();

  await page.locator(".js-filter-toggle").click();
  await expect(page.locator("#search-filters")).toHaveClass(/is-open/);
  const filtered = page.waitForResponse(
    (response) => response.url().includes("/api2/search/") && response.url().includes("search_ftypes=image"),
  );
  await page.locator('.nf-ftype:has(input[name="search_ftypes"][value="image"])').click();
  await page.locator(".js-search-apply-filters").click();
  await filtered;
  await expect(page).toHaveURL(/search_ftypes=image/);
  await expect(page.locator("#search-filters")).not.toHaveClass(/is-open/);
});

test("quick search inside a library carries the library and folder scope", async ({ page }) => {
  const state = readState();
  const repoId = await createRepo(state.baseURL, state.adminToken, "search-context-repo");
  const otherId = await createRepo(state.baseURL, state.adminToken, "search-context-other");
  await uploadFile(state.baseURL, state.adminToken, repoId, "/", "contextonly.txt", "context");
  await uploadFile(state.baseURL, state.adminToken, otherId, "/", "contextonly.txt", "context");

  await page.goto(`/libraries/${repoId}/files/`);
  await page.locator(".js-quick-search").fill("contextonly");
  await page.locator(".js-quick-search").press("Enter");
  await page.waitForURL(/\/search\/\?/);
  const url = new URL(page.url());
  expect(url.searchParams.get("search_repo_id")).toBe(repoId);
  await expect(page.locator("#search-results li")).toHaveCount(1);
  await expect(page.getByText("search-context-repo").first()).toBeVisible();
});

test("result filename opens the file and the folder path opens the folder", async ({ page }) => {
  await page.goto("/search/?q=nested");
  const row = page.locator("#search-results li").first();
  const nameLink = row.locator("a.nf-srh-name");
  await expect(nameLink).toHaveText("nested.txt");
  const fileHref = await nameLink.getAttribute("href");
  expect(fileHref).toMatch(/\/libraries\/[^/]+\/files\/subdir\/nested\.txt$/);

  const crumbs = row.locator(".nf-srh-crumbs a");
  await expect(crumbs.last()).toHaveAttribute("href", /\/libraries\/[^/]+\/files\/subdir$/);
  await expect(crumbs.last()).toHaveText("subdir");

  const fileRes = await page.request.get(fileHref!);
  expect(fileRes.ok()).toBeTruthy();

  // The anchors navigate for real: the name opens the file preview, and the
  // parent segment opens the folder page.
  await nameLink.click();
  await expect(page).toHaveURL(/\/libraries\/[^/]+\/files\/subdir\/nested\.txt$/);
  await page.goBack();
  await expect(page.locator("#search-results li").first()).toBeVisible();
  await page.locator("#search-results li .nf-srh-crumbs a").last().click();
  await expect(page).toHaveURL(/\/libraries\/[^/]+\/files\/subdir$/);
});

test("numbered pages are real URLs and keep the filters", async ({ page }) => {
  const state = readState();
  const repoId = await createRepo(state.baseURL, state.adminToken, "search-paging-repo");
  const files = Array.from({ length: 21 }, (_, i) => `pagedonly-${String(i + 1).padStart(2, "0")}.txt`);
  for (const name of files) {
    await uploadFile(state.baseURL, state.adminToken, repoId, "/", name, `content ${name}\n`);
  }

  await page.goto("/search/?q=pagedonly");
  const rows = page.locator("#search-results li");
  await expect(rows).toHaveCount(20);
  const pager = page.locator("#search-pager");
  await expect(pager).toBeVisible();
  await expect(pager).toContainText("1–20 of 21");
  const second = pager.locator('a[href*="page=2"]').first();
  await expect(second).toHaveAttribute("href", /\?q=pagedonly&page=2$/);

  await second.click();
  await expect(page).toHaveURL(/\/search\/\?q=pagedonly&page=2$/);
  await expect(rows).toHaveCount(1);
  await expect(pager).toContainText("21–21 of 21");
  await expect(pager.locator('[aria-current="page"]')).toHaveText("2");

  // Filters are carried into every page link.
  await page.goto("/search/?q=pagedonly&search_ftypes=text");
  await expect(
    page.locator('#search-pager a[href*="page=2"]').first(),
  ).toHaveAttribute("href", /search_ftypes=text.*page=2/);

  // Changing a filter while on page 2 goes back to page 1 and drops `page`.
  await page.goto("/search/?q=pagedonly&page=2");
  await expect(rows).toHaveCount(1);
  const filtered = page.waitForResponse(
    (response) => response.url().includes("/api2/search/") && response.url().includes("search_ftypes=text"),
  );
  await page.locator('input[name="search_ftypes"][value="text"]').check({ force: true });
  await filtered;
  await expect(page).toHaveURL(/\/search\/\?q=pagedonly&search_ftypes=text$/);
  await expect(rows).toHaveCount(20);
  await expect(pager).toContainText("1–20 of 21");
});

test("returning from a file restores the same result page and scroll position", async ({ page }) => {
  const state = readState();
  const repoId = await createRepo(state.baseURL, state.adminToken, "search-scroll-repo");
  const files = Array.from({ length: 21 }, (_, i) => `scrollonly-${String(i + 1).padStart(2, "0")}.txt`);
  for (const name of files) {
    await uploadFile(state.baseURL, state.adminToken, repoId, "/", name, `content ${name}\n`);
  }

  await page.goto("/search/?q=scrollonly");
  const main = page.locator("main");
  await main.evaluate((el) => {
    el.scrollTop = 220;
  });
  await page.waitForTimeout(150);
  const before = await main.evaluate((el) => el.scrollTop);
  expect(before).toBeGreaterThan(0);

  // Click without Playwright's auto-scroll: a real user clicks a row that is
  // already visible, and the saved offset must be the one that gets restored.
  await page.evaluate(() => {
    (document.querySelectorAll("#search-results a.nf-srh-name")[1] as HTMLAnchorElement).click();
  });
  await expect(page).toHaveURL(/\/libraries\/[^/]+\/files\/scrollonly-02\.txt$/);
  await page.goBack();
  await expect(page).toHaveURL(/\/search\/\?q=scrollonly/);
  await expect(page.locator("#search-results li")).toHaveCount(20);
  const after = await main.evaluate((el) => el.scrollTop);
  expect(after).toBeGreaterThan(0);
  expect(Math.abs(after - before)).toBeLessThanOrEqual(5);
});
