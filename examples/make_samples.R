# Writes the sample plots used for visual tests, each as:
#   <name>.svg       unigd SVG (what the viewer renders)
#   <name>.ragg.png  ragg reference at the same pixel size
#   <name>.cairo.png unigd's own PNG renderer (Cairo), a second reference
# Usage: Rscript examples/make_samples.R <out_dir> [width] [height]
args <- commandArgs(TRUE)
out <- if (length(args) >= 1) args[1] else "examples/out"
w <- if (length(args) >= 2) as.numeric(args[2]) else 720
h <- if (length(args) >= 3) as.numeric(args[3]) else 576
dir.create(out, showWarnings = FALSE, recursive = TRUE)

suppressPackageStartupMessages(library(ggplot2))

samples <- list(
  long_labels = function() {
    par(mar = c(5, 14, 2, 1))
    barplot(c(3, 7, 2, 5), horiz = TRUE, las = 1,
      names.arg = c("A rather long category label", "Another descriptive label",
                    "Short", "Measurement with units (mm/s)"),
      main = "Long labels in base graphics")
  },
  ggplot_legend = function() {
    print(ggplot(mpg, aes(displ, hwy, colour = class)) + geom_point() +
      labs(title = "Highway mileage by engine displacement", colour = "Vehicle class"))
  },
  rotated_text = function() {
    print(ggplot(mpg, aes(manufacturer, hwy)) + geom_boxplot() +
      theme(axis.text.x = element_text(angle = 45, hjust = 1)) +
      labs(title = "Rotated axis labels"))
  },
  plotmath = function() {
    plot(0:10, 0:10, type = "n", main = expression(paste("Plotmath: ", alpha^2 + beta[i])))
    text(5, 8, expression(hat(beta) == (X^t * X)^{-1} * X^t * y), cex = 1.4)
    text(5, 5, expression(integral(f(x) * dx, a, b) == sqrt(pi)), cex = 1.4)
    text(5, 2, expression(sum(x[i]^2, i == 1, n) / bar(x)), cex = 1.4)
  },
  accented = function() {
    plot(1:10, main = "Accents: café, naïve, Ærøskøbing, Zürich, São Paulo",
      xlab = "Größe (ñ, ç, ł, ő)", ylab = "Ŝtatistiko")
  },
  cjk = function() {
    plot(1:10, main = "CJK: 日本語のタイトル / 中文标题 / 한국어 제목",
      xlab = "横軸ラベル", ylab = "纵轴")
  },
  emoji = function() {
    plot(1:5, pch = 19, main = "Emoji: 📈 🚀 ✅ 🐍")
    text(3, 3, "Results 🎉", cex = 2)
  },
  scatter_100k = function() {
    x <- rnorm(1e5); y <- x + rnorm(1e5)
    plot(x, y, pch = ".", main = "100,000 points")
  },
  facets = function() {
    print(ggplot(mpg, aes(cty, hwy)) + geom_point(alpha = 0.5) +
      facet_wrap(~drv, labeller = label_both) + theme_bw() +
      labs(title = "Facet grid with strip text"))
  },
  lines = function() {
    matplot(apply(matrix(rnorm(2000), 200), 2, cumsum), type = "l", lty = 1, lwd = 1.5,
      main = "Random walks", ylab = "Value", xlab = "Step")
    legend("topleft", legend = paste("Series", 1:10), col = 1:6, lty = 1, cex = 0.7, bty = "n")
  }
)

for (nm in names(samples)) {
  # unigd: draw once, save as SVG and as unigd's Cairo PNG.
  unigd::ugd(width = w, height = h)
  set.seed(1)
  samples[[nm]]()
  unigd::ugd_save(file.path(out, paste0(nm, ".svg")), as = "svg", width = w, height = h)
  unigd::ugd_save(file.path(out, paste0(nm, ".cairo.png")), as = "png", width = w, height = h)
  dev.off()
  # ragg reference: same pixel size at 72 dpi, which matches unigd's units.
  ragg::agg_png(file.path(out, paste0(nm, ".ragg.png")), width = w, height = h, units = "px", res = 72)
  set.seed(1)
  samples[[nm]]()
  dev.off()
  cat("wrote", nm, "\n")
}
