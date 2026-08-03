import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { describe, expect, it } from "vitest";
import { server } from "@/test/setup";
import { ResetPasswordPage } from "@/routes/ResetPasswordPage";

function renderAt(url: string) {
  return render(
    <MemoryRouter initialEntries={[url]}>
      <Routes>
        <Route path="/reset-password" element={<ResetPasswordPage />} />
        <Route path="/login" element={<p>sign in</p>} />
      </Routes>
    </MemoryRouter>,
  );
}

describe("ResetPasswordPage", () => {
  it("navigates to login on success", async () => {
    server.use(http.post("/api/auth/password/reset", () => new HttpResponse(null, { status: 200 })));
    renderAt("/reset-password?token=good");
    await userEvent.type(screen.getByLabelText(/new password/i), "brand-new");
    await userEvent.click(screen.getByRole("button", { name: /update password/i }));
    await waitFor(() => expect(screen.getByText("sign in")).toBeInTheDocument());
  });

  it("shows an inline error for an invalid token", async () => {
    server.use(http.post("/api/auth/password/reset", () => new HttpResponse(null, { status: 400 })));
    renderAt("/reset-password?token=bad");
    await userEvent.type(screen.getByLabelText(/new password/i), "whatever");
    await userEvent.click(screen.getByRole("button", { name: /update password/i }));
    await waitFor(() =>
      expect(screen.getByText(/invalid or has expired/i)).toBeInTheDocument(),
    );
  });
});
