"use strict";
var __decorate = (this && this.__decorate) || function (decorators, target, key, desc) {
    var c = arguments.length, r = c < 3 ? target : desc === null ? desc = Object.getOwnPropertyDescriptor(target, key) : desc, d;
    if (typeof Reflect === "object" && typeof Reflect.decorate === "function") r = Reflect.decorate(decorators, target, key, desc);
    else for (var i = decorators.length - 1; i >= 0; i--) if (d = decorators[i]) r = (c < 3 ? d(r) : c > 3 ? d(target, key, r) : d(target, key)) || r;
    return c > 3 && r && Object.defineProperty(target, key, r), r;
};
var __metadata = (this && this.__metadata) || function (k, v) {
    if (typeof Reflect === "object" && typeof Reflect.metadata === "function") return Reflect.metadata(k, v);
};
var __param = (this && this.__param) || function (paramIndex, decorator) {
    return function (target, key) { decorator(target, key, paramIndex); }
};
Object.defineProperty(exports, "__esModule", { value: true });
exports.AppController = void 0;
const common_1 = require("@nestjs/common");
const app_service_1 = require("./app.service");
let AppController = class AppController {
    constructor(appService) {
        this.appService = appService;
    }
    getHealth() {
        return this.appService.getHealth();
    }
    getNetworks() {
        return this.appService.getNetworks();
    }
    getCapabilities() {
        return this.appService.getCapabilities();
    }
    getNamespaces() {
        return this.appService.getNamespaces();
    }
    getWorkflows() {
        return this.appService.getWorkflows();
    }
    getArticles() {
        return this.appService.getArticles();
    }
    createChallenge(body) {
        return this.appService.createArticleChallenge(body.authorWallet, {
            title: body.title,
            content: body.content
        }, body.network, body.creditGrantId, body.sponsorBuilderId);
    }
    submitArticle(body) {
        return this.appService.submitSignedArticle(body.challengeId, body.signature);
    }
    createAuthChallenge(body) {
        return this.appService.createWalletAuthChallenge(body.wallet, body.domain, body.uri, body.network);
    }
    verifyAuthChallenge(body) {
        return this.appService.verifyWalletAuthChallenge(body.challengeId, body.wallet, body.signature);
    }
};
exports.AppController = AppController;
__decorate([
    (0, common_1.Get)("/health"),
    __metadata("design:type", Function),
    __metadata("design:paramtypes", []),
    __metadata("design:returntype", void 0)
], AppController.prototype, "getHealth", null);
__decorate([
    (0, common_1.Get)("/networks"),
    __metadata("design:type", Function),
    __metadata("design:paramtypes", []),
    __metadata("design:returntype", void 0)
], AppController.prototype, "getNetworks", null);
__decorate([
    (0, common_1.Get)("/capabilities"),
    __metadata("design:type", Function),
    __metadata("design:paramtypes", []),
    __metadata("design:returntype", void 0)
], AppController.prototype, "getCapabilities", null);
__decorate([
    (0, common_1.Get)("/namespaces"),
    __metadata("design:type", Function),
    __metadata("design:paramtypes", []),
    __metadata("design:returntype", void 0)
], AppController.prototype, "getNamespaces", null);
__decorate([
    (0, common_1.Get)("/workflows"),
    __metadata("design:type", Function),
    __metadata("design:paramtypes", []),
    __metadata("design:returntype", void 0)
], AppController.prototype, "getWorkflows", null);
__decorate([
    (0, common_1.Get)("/articles"),
    __metadata("design:type", Function),
    __metadata("design:paramtypes", []),
    __metadata("design:returntype", void 0)
], AppController.prototype, "getArticles", null);
__decorate([
    (0, common_1.Post)("/articles/challenge"),
    __param(0, (0, common_1.Body)()),
    __metadata("design:type", Function),
    __metadata("design:paramtypes", [Object]),
    __metadata("design:returntype", void 0)
], AppController.prototype, "createChallenge", null);
__decorate([
    (0, common_1.Post)("/articles/submit"),
    __param(0, (0, common_1.Body)()),
    __metadata("design:type", Function),
    __metadata("design:paramtypes", [Object]),
    __metadata("design:returntype", void 0)
], AppController.prototype, "submitArticle", null);
__decorate([
    (0, common_1.Post)("/auth/challenge"),
    __param(0, (0, common_1.Body)()),
    __metadata("design:type", Function),
    __metadata("design:paramtypes", [Object]),
    __metadata("design:returntype", void 0)
], AppController.prototype, "createAuthChallenge", null);
__decorate([
    (0, common_1.Post)("/auth/verify"),
    __param(0, (0, common_1.Body)()),
    __metadata("design:type", Function),
    __metadata("design:paramtypes", [Object]),
    __metadata("design:returntype", void 0)
], AppController.prototype, "verifyAuthChallenge", null);
exports.AppController = AppController = __decorate([
    (0, common_1.Controller)(),
    __metadata("design:paramtypes", [app_service_1.AppService])
], AppController);
