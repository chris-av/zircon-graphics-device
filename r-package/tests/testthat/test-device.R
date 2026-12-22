# Each test runs R in a child process against a fake viewer, so nothing here
# needs a display. The fake viewer logs every message it receives.

wait_for <- function(log, pattern, timeout = 5) {
  deadline <- Sys.time() + timeout
  while (Sys.time() < deadline) {
    if (any(grepl(pattern, fake_log(log)))) return(TRUE)
    Sys.sleep(0.05)
  }
  FALSE
}

test_that("loading the package changes nothing", {
  rt <- new_runtime_dir()
  out <- run_r(c(
    "before <- getOption('device')",
    "library(rplot)",
    "cat('SAME', identical(before, getOption('device')), '\\n')"
  ), rt)
  expect_true(any(grepl("SAME TRUE", out)), info = paste(out, collapse = "\n"))
})

test_that("an interactive plot reaches the viewer", {
  rt <- new_runtime_dir()
  log <- tempfile()
  pid <- start_fake_viewer(rt, log, c("--size", "640x480"))
  on.exit(stop_process(pid))
  out <- run_r(c(
    "options(device = rplot::rplot)",
    "plot(1:10)",
    "Sys.sleep(1)",
    "print(rplot::rplot_status()$connected)",
    "print(dev.size('px'))",
    "dev.off()",
    "cat('DONE\\n')"
  ), rt)
  txt <- paste(out, collapse = "\n")
  expect_match(txt, "DONE")
  expect_match(txt, "\\[1\\] TRUE")
  expect_match(txt, "640 480")
  l <- fake_log(log)
  expect_true(any(grepl("^Hello ", l)))
  expect_true(any(grepl("^PlotChanged 0 640x480$", l)), info = paste(l, collapse = "\n"))
  expect_true(any(l == "SessionClosed") || any(l == "Disconnected"))
})

test_that("the viewer can ask for a plot at another size", {
  rt <- new_runtime_dir()
  log <- tempfile()
  pid <- start_fake_viewer(rt, log, c("--request", "300x200"))
  on.exit(stop_process(pid))
  run_r(c("options(device = rplot::rplot)", "plot(1:10)", "Sys.sleep(1)", "dev.off()"), rt)
  expect_true(any(grepl("^RenderResult 1 0 300x200$", fake_log(log))),
              info = paste(fake_log(log), collapse = "\n"))
})

test_that("Rscript never contacts the viewer", {
  rt <- new_runtime_dir()
  log <- tempfile()
  pid <- start_fake_viewer(rt, log)
  on.exit(stop_process(pid))
  wd <- tempfile(); dir.create(wd)
  out <- run_r(c(
    sprintf("setwd('%s')", wd),
    "options(device = rplot::rplot)",
    "plot(1:10)",
    "cat('DEV', names(dev.cur()), '\\n')",
    "invisible(dev.off())"
  ), rt, interactive = FALSE)
  expect_match(paste(out, collapse = "\n"), "DEV pdf")
  expect_false(any(grepl("Hello", fake_log(log))))
  expect_false(any(grepl("rplot:", out)))  # no warning either
})

test_that("knitr never contacts the viewer", {
  skip_if_not_installed("knitr")
  rt <- new_runtime_dir()
  log <- tempfile()
  pid <- start_fake_viewer(rt, log)
  on.exit(stop_process(pid))
  wd <- tempfile(); dir.create(wd)
  writeLines(c("```{r}", "plot(1:10)", "```"), file.path(wd, "doc.Rmd"))
  out <- run_r(c(
    sprintf("setwd('%s')", wd),
    "options(device = rplot::rplot)",
    "knitr::knit('doc.Rmd', quiet = TRUE)",
    "cat('KNIT', file.exists('doc.md'), '\\n')"
  ), rt)
  expect_match(paste(out, collapse = "\n"), "KNIT TRUE")
  expect_false(any(grepl("Hello", fake_log(log))))
})

test_that("no viewer and no display: one warning, then the fallback", {
  rt <- new_runtime_dir()
  wd <- tempfile(); dir.create(wd)
  out <- run_r(c(
    sprintf("setwd('%s')", wd),
    "options(device = rplot::rplot)",
    "plot(1:10)",
    "cat('DEV', names(dev.cur()), '\\n')",
    "invisible(dev.off())",
    "plot(1:10)",
    "invisible(dev.off())"
  ), rt)
  txt <- paste(out, collapse = "\n")
  expect_match(txt, "DEV pdf")
  # R prints each warning as a line starting "rplot: ".
  expect_equal(sum(grepl("^rplot: ", out)), 1, info = txt)
})

test_that("R keeps working when the viewer dies", {
  rt <- new_runtime_dir()
  log <- tempfile()
  # Exits after Hello + a few messages: mid-session.
  pid <- start_fake_viewer(rt, log, c("--exit-after", "3"))
  on.exit(stop_process(pid))
  out <- run_r(c(
    "options(device = rplot::rplot)",
    "plot(1:10)",
    "Sys.sleep(1)",
    "for (i in 1:3) { plot(i); Sys.sleep(0.2) }",
    "print(rplot::rplot_status()$connected)",
    "dev.off()",
    "cat('ALIVE\\n')"
  ), rt)
  txt <- paste(out, collapse = "\n")
  expect_true(any(fake_log(log) == "Exiting"))
  expect_match(txt, "\\[1\\] FALSE")
  expect_match(txt, "ALIVE")
})

test_that("a forked child does not touch the socket", {
  skip_on_os("windows")
  rt <- new_runtime_dir()
  log <- tempfile()
  pid <- start_fake_viewer(rt, log)
  on.exit(stop_process(pid))
  out <- run_r(c(
    "options(device = rplot::rplot)",
    "plot(1:10)",
    "Sys.sleep(0.5)",
    "n0 <- 0",
    "res <- parallel::mclapply(1:2, function(i) { plot(i); dev.off(); i }, mc.cores = 2)",
    "Sys.sleep(0.5)",
    "plot(2:3)",
    "Sys.sleep(0.5)",
    "dev.off()",
    "cat('FORK', unlist(res), '\\n')"
  ), rt)
  expect_match(paste(out, collapse = "\n"), "FORK 1 2")
  l <- fake_log(log)
  # One session: exactly one Hello, and the parent kept working after the fork.
  expect_equal(sum(grepl("^Hello", l)), 1, info = paste(l, collapse = "\n"))
  expect_true(any(grepl("^PlotChanged 1 ", l)), info = paste(l, collapse = "\n"))
})

test_that("ggsave() works while the viewer is open, and leaves the device alone", {
  skip_if_not_installed("ggplot2")
  rt <- new_runtime_dir()
  log <- tempfile()
  pid <- start_fake_viewer(rt, log)
  on.exit(stop_process(pid))
  out_file <- tempfile(fileext = ".png")
  out <- run_r(c(
    "options(device = rplot::rplot)",
    "library(ggplot2)",
    "p <- ggplot(mtcars, aes(wt, mpg)) + geom_point()",
    "print(p)",
    "d <- dev.cur()",
    sprintf("ggsave('%s', p, width = 4, height = 3, dpi = 72)", out_file),
    "cat('SAME_DEVICE', identical(dev.cur(), d), '\\n')",
    "Sys.sleep(0.5)",
    "invisible(dev.off())"
  ), rt)
  txt <- paste(out, collapse = "\n")
  expect_true(file.exists(out_file), info = txt)
  expect_match(txt, "SAME_DEVICE TRUE")
  expect_true(any(grepl("^PlotChanged 0 ", fake_log(log))), info = txt)
})
