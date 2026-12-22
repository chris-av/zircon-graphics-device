# Milestone 2: the viewer asks for plots at new sizes (resizing) and for older
# plots (history) while R sleeps, computes or removes plots.

log_text <- function(log) paste(fake_log(log), collapse = "\n")

test_that("requests during Sys.sleep are served without changing the sleep", {
  rt <- new_runtime_dir()
  log <- tempfile()
  # A request every 100 ms, as during a window drag.
  pid <- start_fake_viewer(rt, log, c("--request", "300x200", "--request-every", "100"))
  on.exit(stop_process(pid))
  out <- run_r(c(
    "options(device = rplot::rplot)",
    "plot(1:10)",
    "t <- system.time(Sys.sleep(2))[['elapsed']]",
    "cat('SLEPT', t, '\\n')",
    "invisible(dev.off())"
  ), rt)
  txt <- paste(out, collapse = "\n")
  slept <- as.numeric(sub(".*SLEPT ([0-9.]+).*", "\\1", grep("^SLEPT ", out, value = TRUE)))
  expect_length(slept, 1)
  expect_gte(slept, 1.95)
  expect_lte(slept, 2.5)
  l <- fake_log(log)
  results <- grep("^RenderResult ", l, value = TRUE)
  # Requests alternate between two sizes; both must come back while R sleeps.
  expect_gte(length(results), 5)
  expect_true(any(grepl(" 0 300x200$", results)), info = log_text(log))
  expect_true(any(grepl(" 0 320x210$", results)), info = log_text(log))
})

test_that("a request while R computes gets Busy, then the plot once R is free", {
  rt <- new_runtime_dir()
  log <- tempfile()
  pid <- start_fake_viewer(rt, log, c("--request", "300x200", "--request-delay", "300"))
  on.exit(stop_process(pid))
  out <- run_r(c(
    "options(device = rplot::rplot)",
    "plot(1:10)",
    "t0 <- Sys.time(); n <- 0",
    "while (difftime(Sys.time(), t0, units = 'secs') < 1.5) n <- n + 1",
    "cat('COMPUTED\\n')",
    "Sys.sleep(1)",
    "invisible(dev.off())"
  ), rt)
  expect_match(paste(out, collapse = "\n"), "COMPUTED")
  l <- fake_log(log)
  busy <- which(l == "Busy 1")
  result <- which(l == "RenderResult 1 0 300x200")
  expect_length(busy, 1)
  expect_length(result, 1)
  expect_true(length(busy) == 1 && length(result) == 1 && busy < result, info = log_text(log))
  # The answer to the request is not sent a second time as a new frame.
  expect_false(any(l == "PlotChanged 0 300x200"), info = log_text(log))
})

test_that("an older plot can be fetched at a new size", {
  rt <- new_runtime_dir()
  log <- tempfile()
  pid <- start_fake_viewer(rt, log, c("--request", "300x200", "--request-plot", "0"))
  on.exit(stop_process(pid))
  run_r(c(
    "options(device = rplot::rplot)",
    "plot(1:10)",
    "plot(10:1)",
    "Sys.sleep(1)",
    "invisible(dev.off())"
  ), rt)
  l <- fake_log(log)
  expect_true(any(grepl("^PlotChanged 1 ", l)), info = log_text(log))
  expect_true(any(l == "RenderResult 1 0 300x200"), info = log_text(log))
})

test_that("removed and cleared plots leave the viewer's history", {
  rt <- new_runtime_dir()
  log <- tempfile()
  pid <- start_fake_viewer(rt, log)
  on.exit(stop_process(pid))
  run_r(c(
    "options(device = rplot::rplot)",
    "plot(1); plot(2); plot(3)",
    "Sys.sleep(0.5)",
    "unigd::ugd_remove(page = 2)",
    "Sys.sleep(0.5)",
    "unigd::ugd_clear()",
    "Sys.sleep(0.5)",
    "invisible(dev.off())"
  ), rt)
  l <- fake_log(log)
  expect_true(any(l == "History [0, 1, 2]"), info = log_text(log))
  expect_true(any(l == "PlotRemoved 1"), info = log_text(log))
  expect_true(any(l == "History [0, 2]"), info = log_text(log))
  expect_true(any(l == "History []"), info = log_text(log))
})

test_that("the viewer can export a plot as PDF through R", {
  rt <- new_runtime_dir()
  log <- tempfile()
  pid <- start_fake_viewer(rt, log, "--export-pdf")
  on.exit(stop_process(pid))
  run_r(c("options(device = rplot::rplot)", "plot(1:10)", "Sys.sleep(1)", "invisible(dev.off())"), rt)
  exported <- grep("^Exported 100 ", fake_log(log), value = TRUE)
  expect_length(exported, 1)
  expect_match(exported, "bytes, starts \"%PDF\"", fixed = TRUE, info = log_text(log))
})

test_that("a zoomed request keeps the window size and enlarges the content", {
  rt <- new_runtime_dir()
  log <- tempfile()
  pid <- start_fake_viewer(rt, log, c("--request", "800x600", "--request-zoom", "1.25"))
  on.exit(stop_process(pid))
  run_r(c("options(device = rplot::rplot)", "plot(1:10)", "Sys.sleep(1)", "invisible(dev.off())"), rt)
  # The SVG is 800x600 (not 1000x750); its viewBox is the smaller page.
  expect_true(any(fake_log(log) == "RenderResult 1 0 800x600 zoom 1.25 viewBox 640x480"),
              info = log_text(log))
})
