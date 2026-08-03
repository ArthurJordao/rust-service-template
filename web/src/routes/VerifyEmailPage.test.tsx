import { render, screen, waitFor } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { describe, expect, it } from "vitest";
import { server } from "@/test/setup";
import { VerifyEmailPage } from "@/routes/VerifyEmailPage";

function renderAt(url: string) {
  return render(
    <MemoryRouter initialEntries={[url]}>
      <Routes>
        <Route path="/verify-email" element={<VerifyEmailPage />} />
      </Routes>
    </MemoryRouter>,
  );
}

describe("VerifyEmailPage", () => {
  it("shows success when verification succeeds", async () => {
    server.use(http.post("/api/auth/email/verify", () => new HttpResponse(null, { status: 200 })));
    renderAt("/verify-email?token=good");
    await waitFor(() => expect(screen.getByText(/your email is verified/i)).toBeInTheDocument());
  });

  it("shows an error when verification fails", async () => {
    server.use(http.post("/api/auth/email/verify", () => new HttpResponse(null, { status: 400 })));
    renderAt("/verify-email?token=bad");
    await waitFor(() =>
      expect(screen.getByText(/invalid or has expired/i)).toBeInTheDocument(),
    );
  });
});
