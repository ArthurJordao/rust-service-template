import { apiFetch } from "@/lib/fetchClient";
import type { AccessTokenResponse } from "@/api/types";
import type { components } from "@/api/schema";

type LoginResponse = components["schemas"]["LoginResponse"];

export const login = (email: string, password: string) =>
  apiFetch<LoginResponse>("/auth/login", { method: "POST", body: { email, password }, auth: false });

export const register = (email: string, password: string) =>
  apiFetch<AccessTokenResponse>("/auth/register", { method: "POST", body: { email, password }, auth: false });

export const logout = (access_token: string | null) =>
  apiFetch<void>("/auth/logout", { method: "POST", body: { access_token }, auth: false });

export const forgotPassword = (email: string) =>
  apiFetch<void>("/auth/password/forgot", { method: "POST", body: { email }, auth: false });

export const resetPassword = (token: string, new_password: string) =>
  apiFetch<void>("/auth/password/reset", { method: "POST", body: { token, new_password }, auth: false });

export const verifyEmail = (token: string) =>
  apiFetch<void>("/auth/email/verify", { method: "POST", body: { token }, auth: false });

export const resendVerification = (email: string) =>
  apiFetch<void>("/auth/email/verify/resend", { method: "POST", body: { email }, auth: false });
