import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { MemoryRouter } from "react-router-dom";
import { describe, expect, it } from "vitest";
import { server } from "@/test/setup";
import { ForgotPasswordPage } from "@/routes/ForgotPasswordPage";

describe("ForgotPasswordPage", () => {
  it("shows the neutral message after submit", async () => {
    server.use(http.post("/api/auth/password/forgot", () => new HttpResponse(null, { status: 200 })));
    render(<MemoryRouter><ForgotPasswordPage /></MemoryRouter>);
    await userEvent.type(screen.getByLabelText(/email/i), "a@b.c");
    await userEvent.click(screen.getByRole("button", { name: /send reset link/i }));
    await waitFor(() =>
      expect(screen.getByText(/if that account exists/i)).toBeInTheDocument(),
    );
  });
});
