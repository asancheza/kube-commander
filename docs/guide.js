"use strict";

const search = document.querySelector("#doc-search");
const sections = [...document.querySelectorAll("[data-doc]")];
const searchIndex = sections.map((section) => ({
  section,
  text: `${section.textContent} ${section.dataset.keywords || ""}`.toLocaleLowerCase(),
  link: document.querySelector(`.toc a[href="#${section.id}"]`),
}));
const searchStatus = document.querySelector("#search-status");
const emptySearch = document.querySelector("#search-empty");

function filterDocumentation() {
  const words = search.value.toLocaleLowerCase().trim().split(/\s+/).filter(Boolean);
  let matches = 0;
  for (const entry of searchIndex) {
    const visible = words.every((word) => entry.text.includes(word));
    entry.section.hidden = !visible;
    if (entry.link) entry.link.hidden = !visible;
    if (visible) matches++;
  }
  for (const group of document.querySelectorAll(".toc-group")) {
    let link = group.nextElementSibling;
    let visible = false;
    while (link && !link.classList.contains("toc-group")) {
      if (!link.hidden) visible = true;
      link = link.nextElementSibling;
    }
    group.hidden = !visible;
  }
  emptySearch.hidden = matches !== 0;
  searchStatus.textContent = words.length ? `${matches} of ${sections.length} sections match. Clear search to see everything.` : "";
}

search.addEventListener("input", filterDocumentation);
document.querySelector("#clear-search").addEventListener("click", () => {
  search.value = "";
  filterDocumentation();
  search.focus();
});
document.addEventListener("keydown", (event) => {
  const editing = event.target instanceof HTMLElement &&
    (event.target.closest("input, textarea, select, [contenteditable]") !== null);
  if (event.key === "/" && !editing && !event.ctrlKey && !event.metaKey && !event.altKey) {
    event.preventDefault();
    search.focus();
  } else if (event.key === "Escape" && document.activeElement === search) {
    search.value = "";
    filterDocumentation();
    search.blur();
  }
});

const tocLinks = [...document.querySelectorAll(".toc a")];
const mobileLayout = window.matchMedia("(max-width: 760px)");
const contentsMenu = document.querySelector(".sidebar details");
contentsMenu.open = !mobileLayout.matches;
mobileLayout.addEventListener("change", (event) => {
  contentsMenu.open = !event.matches;
});
for (const link of document.querySelectorAll('a[href^="#"]')) {
  link.addEventListener("click", () => {
    const target = document.getElementById(link.getAttribute("href").slice(1));
    if (target?.closest("[data-doc]")?.hidden) {
      search.value = "";
      filterDocumentation();
    }
    if (mobileLayout.matches && link.closest(".toc")) contentsMenu.open = false;
  });
}

const observer = new IntersectionObserver((entries) => {
  const entry = entries.find((item) => item.isIntersecting && !item.target.hidden);
  if (!entry) return;
  for (const link of tocLinks) {
    if (link.hash === `#${entry.target.id}`) link.setAttribute("aria-current", "location");
    else link.removeAttribute("aria-current");
  }
}, { rootMargin: "-90px 0px -65% 0px" });
sections.forEach((section) => observer.observe(section));
